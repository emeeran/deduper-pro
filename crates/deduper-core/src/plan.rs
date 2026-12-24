//! Turn a selection into a validated action plan. The safety invariants live here.
use crate::model::{fmt_size, MatchKind, ScanResult};
use crate::rules::Selection;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Move to `<dir>/<batch>/<original path>`.
    MoveTo(PathBuf),
    /// freedesktop.org Trash.
    Trash,
    /// Permanent delete (byte-verified against the keeper).
    Delete,
    /// Replace with a hardlink to the keeper (exact groups only).
    Hardlink,
    /// Replace with a symlink to the keeper (exact groups only).
    Symlink,
    /// Replace with a copy-on-write clone of the keeper (exact groups, btrfs/XFS/bcachefs). The
    /// file stays independent (editing one never changes the other) but shares disk blocks.
    Reflink,
}

impl Action {
    pub fn verb(&self) -> &'static str {
        match self {
            Action::MoveTo(_) => "Move",
            Action::Trash => "Move to Trash",
            Action::Delete => "Permanently delete",
            Action::Hardlink => "Replace with hardlinks",
            Action::Symlink => "Replace with symlinks",
            Action::Reflink => "Replace with copy-on-write clones",
        }
    }
    pub fn key(&self) -> &'static str {
        match self {
            Action::MoveTo(_) => "move",
            Action::Trash => "trash",
            Action::Delete => "delete",
            Action::Hardlink => "hardlink",
            Action::Symlink => "symlink",
            Action::Reflink => "reflink",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanOp {
    pub file: usize,
    pub group: usize,
    pub src: PathBuf,
    pub keeper: PathBuf,
    pub exact: bool,
    pub size: u64,
    pub mtime_ns: i64,
    pub ino: u64,
    pub mode: u32,
    /// Destination for moves (other actions compute theirs at run time).
    pub dst: Option<PathBuf>,
    /// Cloud files: the checksums seen at scan time, re-checked before the file is moved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remote_hashes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub action: Action,
    pub batch: String,
    pub ops: Vec<PlanOp>,
    pub bytes: u64,
    pub warnings: Vec<String>,
    /// Every dupes-found batch folder this plan writes to (one per drive for moves).
    #[serde(default)]
    pub dest_roots: Vec<PathBuf>,
}

impl Plan {
    pub fn summary(&self) -> String {
        format!("{} {} files ({})", self.action.verb(), self.ops.len(), fmt_size(self.bytes))
    }
}

/// System locations Deduper refuses to touch unless explicitly allowed.
#[cfg(target_os = "macos")]
pub const PROTECTED: &[&str] = &["/System", "/Library", "/Applications", "/usr", "/bin", "/sbin", "/opt", "/private", "/etc", "/var", "/dev", "/cores"];
#[cfg(not(target_os = "macos"))]
pub const PROTECTED: &[&str] =
    &["/usr", "/etc", "/boot", "/bin", "/sbin", "/lib", "/lib64", "/opt", "/var", "/srv", "/root", "/snap", "/proc", "/sys", "/dev", "/run"];

/// Whether a path lies in a protected system location. Removable drives mount under /run/media on
/// many Linux systems: those hold the user's own files, as in `scan::is_system_path`.
pub fn is_protected(p: &Path) -> bool {
    if cfg!(windows) {
        return under_any_drive(p, &["windows", "program files", "program files (x86)", "programdata", "$recycle.bin", "system volume information"]);
    }
    PROTECTED.iter().any(|s| p.starts_with(s)) && !p.starts_with("/run/media")
}

/// Whether a Windows path lies in one of `folders` (lowercase, backslash-separated, relative to the
/// drive) on any drive. Windows ignores case in names, so the comparison does too.
pub fn under_any_drive(p: &Path, folders: &[&str]) -> bool {
    let s = p.to_string_lossy().to_lowercase().replace('/', "\\");
    let Some(i) = s.find(":\\") else { return false };
    let rest = &s[i + 2..];
    folders.iter().any(|f| rest == *f || rest.strip_prefix(f).is_some_and(|r| r.starts_with('\\')))
}

pub fn batch_name() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (y, mo, d, h, mi, s) = crate::sys::local_time(secs);
    format!("{:04}-{:02}-{:02}_{:02}{:02}{:02}", y, mo, d, h, mi, s)
}

/// Destination for a moved file: the original absolute path re-rooted under the batch folder,
/// so names never collide and the layout is obvious when restoring by hand.
pub fn move_destination(dir: &Path, batch: &str, src: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut dst = dir.join(batch);
    for c in src.components() {
        match c {
            // `..` (possible in an imported list) must not lead out of the batch folder.
            Component::RootDir | Component::ParentDir => {}
            // Joining a drive or share as it is would replace the whole path: it becomes a folder
            // (`C`, or `server\share`).
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => dst.push((d as char).to_string()),
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    dst.push(server);
                    dst.push(share);
                }
                Prefix::Verbatim(n) | Prefix::DeviceNS(n) => dst.push(n),
            },
            c => dst.push(c),
        }
    }
    dst
}

pub fn build_plan(r: &ScanResult, sel: &Selection, action: Action, allow_system: bool) -> Result<Plan, String> {
    if crate::cloud::is_cloud_result(r) {
        return crate::cloud::build_plan(r, sel, &action);
    }
    let batch = batch_name();
    let mut ops = Vec::new();
    let mut warnings = Vec::new();
    // Moves stay on the file's own drive: files on another drive than the chosen folder go to
    // `<that drive's mount point>/dupes-found`, so every move is an atomic rename, never a copy.
    let main_dev = match &action {
        Action::MoveTo(dir) => crate::paths::device_of(dir),
        _ => None,
    };
    let mut per_volume: std::collections::HashMap<u64, Option<PathBuf>> = std::collections::HashMap::new();
    let mut dest_roots: Vec<PathBuf> = Vec::new();
    for (gi, g) in r.groups.iter().enumerate() {
        let marked: Vec<usize> = g.members.iter().copied().filter(|&m| sel.marked[m]).collect();
        if marked.is_empty() {
            continue;
        }
        // Invariant 1: every group keeps at least one file.
        if marked.len() == g.members.len() {
            return Err(format!("Group {} would lose every copy ({}); unmark at least one file.", gi + 1, r.files[g.members[0]].path.display()));
        }
        let keeper = sel.keeper[gi];
        if sel.marked[keeper] {
            return Err(format!("The keeper of group {} is marked: {}", gi + 1, r.files[keeper].path.display()));
        }
        let exact = g.kind == MatchKind::Exact;
        for m in marked {
            let f = &r.files[m];
            // Invariant 2: reference (protected) folders are never modified.
            if f.reference {
                return Err(format!("{} is in a protected folder and cannot be changed.", f.path.display()));
            }
            if !allow_system && is_protected(&f.path.to_path_buf()) {
                return Err(format!("{} is in a system folder. Deduper does not change system files.", f.path.display()));
            }
            let kf = &r.files[keeper];
            if f.dev == kf.dev && f.ino == kf.ino {
                warnings.push(format!("Skipped {}: it is a hardlink of the keeper, removing it frees no space.", f.path.display()));
                continue;
            }
            // Byte-identical checks only make sense for exact content.
            let identical = exact
                || (g.exact_sets[g.members.iter().position(|&x| x == m).unwrap()] != 0
                    && g.exact_sets[g.members.iter().position(|&x| x == m).unwrap()] == g.exact_sets[g.members.iter().position(|&x| x == keeper).unwrap()]);
            match &action {
                Action::Delete | Action::Hardlink | Action::Symlink | Action::Reflink if !identical => {
                    return Err(format!(
                        "{} only looks similar to its keeper. Similar files can be moved to dupes-found or the Trash, not {}.",
                        f.path.display(),
                        match action {
                            Action::Delete => "permanently deleted",
                            _ => "replaced by links",
                        }
                    ));
                }
                Action::Hardlink if f.dev != kf.dev => {
                    warnings.push(format!("Skipped {}: hardlinks cannot cross filesystems.", f.path.display()));
                    continue;
                }
                Action::Reflink if f.dev != kf.dev => {
                    warnings.push(format!("Skipped {}: clones cannot cross filesystems.", f.path.display()));
                    continue;
                }
                _ => {}
            }
            let dst = match &action {
                Action::MoveTo(dir) => {
                    let base = if Some(f.dev) == main_dev {
                        dir.clone()
                    } else {
                        let chosen = per_volume.entry(f.dev).or_insert_with(|| {
                            let root = crate::paths::mount_root(&f.path.to_path_buf());
                            let cand = root.join("dupes-found");
                            let same_drive = crate::paths::device_of(&cand) == Some(f.dev);
                            if same_drive && crate::paths::writable(&cand) {
                                Some(cand)
                            } else {
                                warnings.push(format!(
                                    "{} is read-only for you, so its duplicates will be copied to {} (slower; each copy is verified before the original is removed).",
                                    root.display(),
                                    dir.display()
                                ));
                                None
                            }
                        });
                        chosen.clone().unwrap_or_else(|| dir.clone())
                    };
                    let root = base.join(&batch);
                    if !dest_roots.contains(&root) {
                        dest_roots.push(root);
                    }
                    Some(move_destination(&base, &batch, &f.path.to_path_buf()))
                }
                _ => None,
            };
            ops.push(PlanOp {
                file: m,
                group: gi,
                src: f.path.to_path_buf(),
                keeper: kf.path.to_path_buf(),
                exact: identical,
                size: f.size,
                mtime_ns: f.mtime_ns,
                ino: f.ino,
                mode: f.mode,
                dst,
                remote_hashes: vec![],
            });
        }
    }
    if ops.iter().any(|o| dest_roots.iter().any(|d| d.starts_with(&o.src))) {
        return Err("The dupes-found folder cannot be inside a file being moved.".into());
    }
    // Space facts the user should know before confirming.
    let removes = matches!(action, Action::Delete | Action::Trash | Action::MoveTo(_) | Action::Hardlink | Action::Reflink | Action::Symlink);
    if removes {
        let shared = ops.iter().filter(|o| r.files[o.file].nlink > 1).count();
        if shared > 0 {
            warnings.push(format!("{} of these files have other hardlinks outside this scan; removing them frees no space until every link is gone.", shared));
        }
        // One statfs per drive, not per file: on a slow or network drive a per-file call adds up.
        let mut by_dev: std::collections::HashMap<u64, &Path> = std::collections::HashMap::new();
        for o in &ops {
            by_dev.entry(r.files[o.file].dev).or_insert(&o.src);
        }
        let mut snap_fs: Vec<&'static str> = by_dev.values().filter_map(|p| crate::paths::snapshot_fs(p)).collect();
        snap_fs.sort();
        snap_fs.dedup();
        if !snap_fs.is_empty() {
            warnings.push(format!(
                "These files are on {}. If you keep snapshots, the space comes back only after the snapshots that hold these files are deleted.",
                snap_fs.join(" and ")
            ));
        }
    }
    if action == Action::Hardlink && !ops.is_empty() {
        warnings.push("Hardlinked copies are one file with several names: editing any of them changes all of them.".into());
    }
    let bytes = ops.iter().map(|o| o.size).sum();
    Ok(Plan { action, batch, ops, bytes, warnings, dest_roots })
}

#[cfg(test)]
mod path_tests {
    use super::{move_destination, under_any_drive};
    use std::path::Path;

    #[test]
    #[cfg(target_os = "linux")]
    fn removable_drives_are_not_system_folders() {
        use super::is_protected;
        assert!(!is_protected(Path::new("/run/media/me/MY USB/photos/a.jpg")));
        assert!(!is_protected(Path::new("/media/me/USB/a.jpg")));
        assert!(is_protected(Path::new("/run/user/1000/doc")));
        assert!(is_protected(Path::new("/run/mediaserver/a")), "a longer name is not the folder");
        assert!(is_protected(Path::new("/usr/lib/a.so")));
    }

    #[test]
    #[cfg(unix)]
    fn a_moved_file_keeps_its_folders_under_the_batch() {
        assert_eq!(move_destination(Path::new("/d"), "b", Path::new("/home/me/a.txt")), Path::new("/d/b/home/me/a.txt"));
        assert_eq!(move_destination(Path::new("/d"), "b", Path::new("/../../a.txt")), Path::new("/d/b/a.txt"));
    }

    #[test]
    #[cfg(windows)]
    fn a_moved_file_keeps_its_drive_and_folders_under_the_batch() {
        let to = |src: &str| move_destination(Path::new(r"D:\dupes"), "b", Path::new(src));
        assert_eq!(to(r"C:\Users\me\a.txt"), Path::new(r"D:\dupes\b\C\Users\me\a.txt"));
        assert_eq!(to(r"\\?\C:\Users\me\a.txt"), Path::new(r"D:\dupes\b\C\Users\me\a.txt"));
        assert_eq!(to(r"\\nas\photos\a.jpg"), Path::new(r"D:\dupes\b\nas\photos\a.jpg"));
    }

    #[test]
    fn windows_folders_match_on_any_drive_and_in_any_case() {
        let sys = ["windows", "program files"];
        assert!(under_any_drive(Path::new(r"C:\Windows\System32\a.dll"), &sys));
        assert!(under_any_drive(Path::new(r"D:\PROGRAM FILES\x"), &sys));
        assert!(under_any_drive(Path::new(r"\\?\C:\windows"), &sys));
        assert!(!under_any_drive(Path::new(r"C:\Windows.old\a"), &sys), "a longer name is not the folder");
        assert!(!under_any_drive(Path::new(r"C:\Users\me\Windows\a"), &sys), "only at the top of the drive");
        assert!(!under_any_drive(Path::new("/home/me/windows"), &sys));
    }
}
