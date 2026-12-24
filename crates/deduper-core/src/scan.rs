//! Parallel directory walker. Reads metadata only: a file's type comes from its extension. The
//! first bytes are read only for files whose extension says nothing, and only when the scan picks
//! files by type. Files that turn out to have a same-size twin are typed by their first bytes
//! later, when the exact pipeline reads them anyway (see `exact::partial_read`).
use crate::category;
use crate::model::{Category, FileEntry, ScanOptions};
use crate::sys::MetaExt;
use globset::{Glob, GlobSet, GlobSetBuilder};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Folder contents the scan does not list as files, for duplicate-folder matching.
#[derive(Default)]
pub struct Outside {
    /// Folders with entries the scan left out: never a copy of another folder.
    pub incomplete: Vec<PathBuf>,
    /// Symbolic links that were not followed: (folder, hash of the link's target). Two folders
    /// can still be copies when they hold links with the same targets.
    pub links: Vec<(PathBuf, u64)>,
}

/// Paths that are never scanned, whatever the user picks.
#[cfg(not(target_os = "macos"))]
pub const SYSTEM_PATHS: &[&str] = &["/proc", "/sys", "/dev", "/run", "/boot", "/snap", "/lost+found"];
#[cfg(target_os = "macos")]
pub const SYSTEM_PATHS: &[&str] = &["/dev", "/System", "/private/var/vm", "/Volumes/Recovery", "/.Spotlight-V100", "/.fseventsd"];

/// Whether a path lies in a system folder. Removable drives mount under /run/media on many
/// systems (Fedora, Arch, openSUSE), so that part of /run is scanned.
pub fn is_system_path(path: &Path) -> bool {
    if cfg!(windows) {
        return crate::plan::under_any_drive(path, &["$recycle.bin", "system volume information", "windows\\winsxs", "windows\\installer"]);
    }
    SYSTEM_PATHS.iter().any(|s| path.starts_with(s)) && !path.starts_with("/run/media")
}

pub struct Walker<'a> {
    opts: &'a ScanOptions,
    excludes: GlobSet,
    cancel: &'a AtomicBool,
    pub seen: AtomicU64,
    pub bytes: AtomicU64,
    out: Mutex<Vec<FileEntry>>,
    errors: Mutex<Vec<(PathBuf, String)>>,
    visited_dirs: Mutex<HashSet<(u64, u64)>>,
    /// Folders with entries the scan left out (see `walk_dir`).
    incomplete: Mutex<Vec<PathBuf>>,
    /// Symbolic links not followed: (folder, hash of the link's target).
    links: Mutex<Vec<(PathBuf, u64)>>,
    placeholders: std::sync::Arc<AtomicU64>,
    /// Read the head of files with an unknown extension (the scan filters or analyzes by type).
    sniff_unknown: bool,
}

pub fn build_globset(patterns: &[String]) -> GlobSet {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        if let Ok(g) = Glob::new(p) {
            b.add(g);
        }
        // Also match bare names anywhere: "node_modules" -> "**/node_modules"
        if !p.contains('/') {
            if let Ok(g) = Glob::new(&format!("**/{}", p)) {
                b.add(g);
            }
        }
    }
    b.build().unwrap_or_else(|_| GlobSet::empty())
}

impl<'a> Walker<'a> {
    pub fn new(opts: &'a ScanOptions, cancel: &'a AtomicBool) -> Self {
        Walker {
            opts,
            excludes: build_globset(&opts.excludes),
            cancel,
            seen: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            out: Mutex::new(Vec::new()),
            errors: Mutex::new(Vec::new()),
            visited_dirs: Mutex::new(HashSet::new()),
            incomplete: Mutex::default(),
            links: Mutex::default(),
            placeholders: Default::default(),
            sniff_unknown: !opts.categories.is_empty() || opts.modes.photos || opts.modes.music || opts.modes.videos || opts.modes.documents,
        }
    }

    /// Count of online-only cloud placeholders skipped (shared so it survives `run`).
    pub fn placeholders_handle(&self) -> std::sync::Arc<AtomicU64> {
        self.placeholders.clone()
    }

    /// The files found, the errors met, and what duplicate-folder matching needs to know about
    /// the entries that are not files.
    pub fn run(self, on_progress: &(dyn Fn(u64, u64) + Sync)) -> (Vec<FileEntry>, Vec<(PathBuf, String)>, Outside) {
        // Nested roots: a file reachable from two roots is listed once, under the deepest root.
        let mut roots: Vec<(usize, PathBuf)> =
            self.opts.roots.iter().enumerate().filter_map(|(i, r)| crate::sys::canonical(&r.path).ok().map(|p| (i, p))).collect();
        // The same folder given twice (e.g. once as normal, once as protected) is scanned once,
        // and protected wins.
        roots.sort_by(|a, b| a.1.cmp(&b.1).then(self.opts.roots[b.0].reference.cmp(&self.opts.roots[a.0].reference)));
        roots.dedup_by(|a, b| a.1 == b.1);
        roots.sort_by_key(|(_, p)| std::cmp::Reverse(p.components().count()));
        let claimed: Vec<PathBuf> = roots.iter().map(|(_, p)| p.clone()).collect();
        roots.par_iter().for_each(|(idx, path)| {
            let skip: Vec<&PathBuf> = claimed.iter().filter(|c| *c != path && c.starts_with(path)).collect();
            match fs::metadata(path) {
                Ok(md) if md.is_dir() => self.walk_dir(path, *idx, crate::sys::device(&md, path), &skip, on_progress),
                Ok(md) if md.is_file() => {
                    self.visit_file(path, *idx, &md, None);
                }
                Ok(_) => {}
                Err(e) => self.errors.lock().unwrap().push((path.clone(), e.to_string())),
            }
        });
        let mut files = self.out.into_inner().unwrap();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        // A path can only be listed once even if roots overlap through symlinks.
        files.dedup_by(|a, b| a.path == b.path);
        // Growing by doubling leaves up to half the list unused; the list lives as long as the
        // results do.
        files.shrink_to_fit();
        let outside = Outside { incomplete: self.incomplete.into_inner().unwrap(), links: self.links.into_inner().unwrap() };
        (files, self.errors.into_inner().unwrap(), outside)
    }

    fn excluded(&self, path: &Path) -> bool {
        is_system_path(path) || self.excludes.is_match(path)
    }

    fn walk_dir(&self, dir: &Path, root: usize, dev: u64, skip: &[&PathBuf], on_progress: &(dyn Fn(u64, u64) + Sync)) {
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        let rd = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(e) => {
                self.errors.lock().unwrap().push((dir.to_path_buf(), e.to_string()));
                self.incomplete.lock().unwrap().push(dir.to_path_buf());
                return;
            }
        };
        let mut subdirs = Vec::new();
        // Every file of this folder shares one copy of its path.
        let shared = std::sync::Arc::new(dir.to_path_buf());
        // Whether every entry was taken: a folder with anything left out (too small, hidden,
        // excluded, unreadable) cannot be called a copy of another folder. A link is never acted
        // on, so it is compared by its target instead.
        let mut complete = true;
        for ent in rd {
            let kept = 'entry: {
                let ent = match ent {
                    Ok(e) => e,
                    Err(e) => {
                        self.errors.lock().unwrap().push((dir.to_path_buf(), e.to_string()));
                        break 'entry false;
                    }
                };
                let path = ent.path();
                if !self.opts.include_hidden && ent.file_name().as_encoded_bytes().starts_with(b".") {
                    break 'entry false;
                }
                if self.excluded(&path) || skip.iter().any(|s| path == **s) {
                    break 'entry false;
                }
                let Ok(ft) = ent.file_type() else { break 'entry false };
                let md = if ft.is_symlink() {
                    if !self.opts.follow_symlinks {
                        // Never follow, never treat a link as a duplicate of its target.
                        let Ok(target) = fs::read_link(&path) else { break 'entry false };
                        let h = xxhash_rust::xxh3::xxh3_64(target.as_os_str().as_encoded_bytes());
                        self.links.lock().unwrap().push((dir.to_path_buf(), h));
                        break 'entry true;
                    }
                    match fs::metadata(&path) {
                        Ok(m) => m,
                        Err(_) => break 'entry false,
                    }
                } else {
                    match ent.metadata() {
                        Ok(m) => m,
                        Err(e) => {
                            self.errors.lock().unwrap().push((path, e.to_string()));
                            break 'entry false;
                        }
                    }
                };
                if md.is_dir() {
                    if self.opts.stay_on_filesystem && crate::sys::device(&md, &path) != dev {
                        break 'entry false;
                    }
                    if self.opts.follow_symlinks && !self.visited_dirs.lock().unwrap().insert(crate::sys::dir_id(&md, &path)) {
                        break 'entry false; // symlink loop
                    }
                    subdirs.push(path);
                    true
                } else if md.is_file() {
                    let kept = self.visit_file(&path, root, &md, Some(&shared));
                    let n = self.seen.load(Ordering::Relaxed);
                    if n.is_multiple_of(2048) {
                        on_progress(n, self.bytes.load(Ordering::Relaxed));
                    }
                    kept
                } else {
                    false // sockets, pipes, devices
                }
            };
            complete &= kept;
        }
        if !complete {
            self.incomplete.lock().unwrap().push(dir.to_path_buf());
        }
        subdirs.par_iter().for_each(|d| self.walk_dir(d, root, dev, skip, on_progress));
    }

    /// Lists a file for the scan; false when it is left out (size limits, cloud placeholder, type).
    /// `dir` is the file's folder, shared with its other files.
    fn visit_file(&self, path: &Path, root: usize, md: &fs::Metadata, dir: Option<&std::sync::Arc<PathBuf>>) -> bool {
        self.seen.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(md.len(), Ordering::Relaxed);
        let size = md.len();
        if size < self.opts.min_size.max(1) || self.opts.max_size.is_some_and(|max| size > max) {
            return false;
        }
        // Online-only cloud files (Nextcloud/ownCloud virtual files, OneDrive/Dropbox placeholders):
        // no data on disk, and opening them would start a download.
        let lname = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if md.allocated_blocks() == 0 && size > 4096 || lname.ends_with(".nextcloud") || lname.ends_with(".owncloud") || lname.ends_with(".icloud") {
            self.placeholders.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        crate::engine::pause_point(self.cancel);
        // Opening a file costs far more than listing it on network shares and spinning disks,
        // so the head is read only when the extension gives no type and the type matters here.
        let ext = category::ext_lower(path);
        let mut category = category::by_extension(&ext);
        if category == Category::Other && self.sniff_unknown {
            category = crate::exact::sniff(path).unwrap_or(category);
        }
        if !self.opts.categories.is_empty() && !self.opts.categories.contains(&category) {
            return false;
        }
        let (dev, ino) = crate::sys::file_id(md, path);
        let entry = FileEntry {
            path: match (dir, path.file_name()) {
                (Some(d), Some(name)) => crate::FilePath::new(d.clone(), name),
                _ => path.into(),
            },
            size,
            dev,
            ino,
            nlink: md.links().min(u32::MAX as u64) as u32,
            mtime_ns: md.mtime_ns(),
            ctime_ns: md.ctime_ns(),
            mode: md.unix_mode(),
            category,
            reference: self.opts.roots[root].reference,
            root: root as u32,
            media: Default::default(),
            remote_hashes: Box::default(),
        };
        self.out.lock().unwrap().push(entry);
        true
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::is_system_path;
    use std::path::Path;

    #[test]
    #[cfg(windows)]
    fn windows_system_folders_are_not_scanned() {
        assert!(is_system_path(Path::new(r"C:\$Recycle.Bin\S-1-5-21")));
        assert!(is_system_path(Path::new(r"C:\Windows\WinSxS\a.dll")));
        assert!(!is_system_path(Path::new(r"C:\Users\me\a.txt")));
    }

    #[test]
    #[cfg(not(windows))]
    fn removable_drives_under_run_media_are_scanned() {
        assert!(!is_system_path(Path::new("/run/media/me/USB/photo.jpg")));
        assert!(!is_system_path(Path::new("/media/me/USB/photo.jpg")));
        assert!(is_system_path(Path::new("/run/user/1000/doc")));
        assert!(is_system_path(Path::new("/proc/1/maps")));
        assert!(!is_system_path(Path::new("/running/notes.txt")), "a prefix of a name is not the folder");
    }
}
