//! Journalled executor and undo. Every operation is written to the journal before the file is
//! touched and marked done after, so a crash mid-batch can be resumed or rolled back.
use crate::exact::files_identical;
use crate::plan::{Action, Plan, PlanOp};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Journal {
    pub(crate) conn: Connection,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchInfo {
    pub id: i64,
    pub created: i64,
    pub action: String,
    /// First dupes-found folder (for display).
    pub dest: Option<String>,
    /// Every dupes-found batch folder (one per drive).
    pub dirs: Vec<String>,
    pub state: String,
    pub ops_done: i64,
    pub bytes: i64,
}

/// A move batch whose files have sat in dupes-found longer than the stale threshold.
#[derive(Debug, Clone, Serialize)]
pub struct StaleBatch {
    pub info: BatchInfo,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ExecReport {
    pub batch_id: i64,
    pub done: usize,
    pub bytes: u64,
    pub skipped: Vec<(PathBuf, String)>,
    pub failed: Vec<(PathBuf, String)>,
    pub cancelled: bool,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct UndoReport {
    pub restored: usize,
    pub skipped: Vec<(PathBuf, String)>,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Journal {
    pub fn open_default() -> anyhow::Result<Journal> {
        let p = crate::paths::journal_db().ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
        Journal::open(&p)
    }

    pub fn open(path: &Path) -> anyhow::Result<Journal> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS batch(id INTEGER PRIMARY KEY, created INTEGER, action TEXT, dest TEXT, state TEXT, bytes INTEGER);
             CREATE TABLE IF NOT EXISTS op(batch INTEGER, seq INTEGER, src TEXT, dst TEXT, keeper TEXT, size INTEGER,
               mtime INTEGER, mode INTEGER, state TEXT, error TEXT, PRIMARY KEY(batch, seq));",
        )?;
        // Columns added after 0.1.0.
        let _ = conn.execute("ALTER TABLE op ADD COLUMN exact INTEGER DEFAULT 0", []);
        // Anything still "running" was interrupted by a crash or power loss.
        conn.execute("UPDATE batch SET state='interrupted' WHERE state='running'", [])?;
        Ok(Journal { conn })
    }

    pub fn batches(&self, limit: usize) -> Vec<BatchInfo> {
        let mut st = match self.conn.prepare(
            "SELECT b.id, b.created, b.action, b.dest, b.state, b.bytes,
                    (SELECT COUNT(*) FROM op WHERE op.batch=b.id AND op.state IN ('done','undone','emptied'))
             FROM batch b ORDER BY b.id DESC LIMIT ?1",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map(params![limit as i64], |r| {
            let all: Option<String> = r.get(3)?;
            let dirs: Vec<String> = all.as_deref().unwrap_or("").lines().filter(|l| !l.is_empty()).map(|l| l.to_string()).collect();
            Ok(BatchInfo {
                id: r.get(0)?,
                created: r.get(1)?,
                action: r.get(2)?,
                dest: dirs.first().cloned(),
                dirs,
                state: r.get(4)?,
                bytes: r.get(5)?,
                ops_done: r.get(6)?,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// Move batches older than `days` that still have files in dupes-found.
    pub fn stale_batches(&self, days: i64) -> Vec<StaleBatch> {
        let cutoff = now() - days * 86400;
        let mut out = Vec::new();
        for b in self.batches(10_000) {
            let cloud = b.action == crate::cloud::ACTION_KEY;
            if (b.action != "move" && !cloud) || b.created > cutoff || !matches!(b.state.as_str(), "done" | "partial" | "interrupted" | "partially undone") {
                continue;
            }
            let (mut files, mut bytes) = (0usize, 0u64);
            for (dst, size) in self.done_dsts(b.id) {
                // Cloud files are not listed again here (that is a network call per file).
                if cloud || Path::new(&dst).is_file() {
                    files += 1;
                    bytes += size;
                }
            }
            if files > 0 {
                out.push(StaleBatch { info: b, files, bytes });
            }
        }
        out
    }

    fn done_dsts(&self, batch: i64) -> Vec<(String, u64)> {
        let Ok(mut st) = self.conn.prepare("SELECT dst, size FROM op WHERE batch=?1 AND state='done' AND dst IS NOT NULL") else { return vec![] };
        st.query_map(params![batch], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// Permanently delete a move batch's files from dupes-found. A file is only deleted while the
    /// copy that was kept still exists (and, for exact matches, is still byte-identical), so
    /// emptying can never remove the last copy. Returns (files deleted, bytes freed, files kept).
    pub fn empty_batch(&mut self, batch: i64) -> anyhow::Result<(usize, u64, Vec<(PathBuf, String)>)> {
        let (action, dest): (String, Option<String>) =
            self.conn.query_row("SELECT action, dest FROM batch WHERE id=?1", params![batch], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if action == crate::cloud::ACTION_KEY {
            return crate::cloud::empty_batch(self, batch);
        }
        anyhow::ensure!(action == "move", "only moved files can be emptied");
        let roots: Vec<PathBuf> = dest.unwrap_or_default().lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect();
        let ops: Vec<(i64, String, String, u64, bool)> = {
            let mut st = self.conn.prepare("SELECT seq, dst, keeper, size, COALESCE(exact, 0) FROM op WHERE batch=?1 AND state='done' AND dst IS NOT NULL")?;
            let rows = st.query_map(params![batch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? as u64, r.get::<_, i64>(4)? != 0)))?;
            rows.flatten().collect()
        };
        let (mut deleted, mut freed, mut kept) = (0usize, 0u64, Vec::new());
        for (seq, dst, keeper, size, exact) in ops {
            let dst = PathBuf::from(dst);
            let keeper = PathBuf::from(keeper);
            if !dst.is_file() {
                continue;
            }
            let safe = match fs::metadata(&keeper) {
                Ok(m) if m.is_file() => !exact || files_identical(&dst, &keeper).unwrap_or(false),
                _ => false,
            };
            if !safe {
                kept.push((dst, "the copy that was kept has changed or is gone, so this one was not deleted".into()));
                continue;
            }
            fs::remove_file(&dst)?;
            self.conn.execute("UPDATE op SET state='emptied' WHERE batch=?1 AND seq=?2", params![batch, seq])?;
            deleted += 1;
            freed += size;
            // Tidy now-empty folders up to the batch folder.
            for dir in dst.ancestors().skip(1) {
                if roots.iter().any(|r| r.starts_with(dir) && r != dir) || fs::remove_dir(dir).is_err() {
                    break;
                }
            }
        }
        for r in &roots {
            if kept.iter().all(|(p, _)| !p.starts_with(r)) {
                let _ = fs::remove_file(r.join("MANIFEST.jsonl"));
                let _ = fs::remove_dir(r);
            }
        }
        let state = if kept.is_empty() { "emptied" } else { "partially emptied" };
        self.conn.execute("UPDATE batch SET state=?2 WHERE id=?1", params![batch, state])?;
        Ok((deleted, freed, kept))
    }

    pub fn last_undoable(&self) -> Option<i64> {
        self.conn
            .query_row(
                "SELECT id FROM batch WHERE state IN ('done','interrupted','partial','partially emptied') AND action != 'delete' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }
}

/// Find (or create) the freedesktop trash for a path: home trash on the same filesystem,
/// otherwise `$topdir/.Trash-$uid` on the file's own volume.
pub fn trash_dir_for(src: &Path) -> std::io::Result<PathBuf> {
    let dev = fs::symlink_metadata(src)?.dev();
    let home_trash = crate::paths::data_home().map(|d| d.join("Trash"));
    if let Some(ht) = &home_trash {
        let _ = fs::create_dir_all(ht.join("files"));
        let _ = fs::create_dir_all(ht.join("info"));
        if fs::metadata(ht).map(|m| m.dev() == dev).unwrap_or(false) {
            return Ok(ht.clone());
        }
    }
    // Walk up to the mount point.
    let mut top = src.parent().unwrap_or(Path::new("/")).to_path_buf();
    while let Some(p) = top.parent() {
        if fs::metadata(p).map(|m| m.dev() != dev).unwrap_or(true) {
            break;
        }
        top = p.to_path_buf();
    }
    let uid = unsafe { libc::getuid() };
    let t = top.join(format!(".Trash-{}", uid));
    fs::create_dir_all(t.join("files"))?;
    fs::create_dir_all(t.join("info"))?;
    Ok(t)
}

fn url_encode_path(p: &Path) -> String {
    let mut s = String::new();
    for b in p.to_string_lossy().as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => s.push(*b as char),
            _ => s.push_str(&format!("%{:02X}", b)),
        }
    }
    s
}

fn local_iso_time() -> String {
    let secs = now();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Move a file to the trash; returns the path of the trashed file.
pub fn trash_file(src: &Path) -> std::io::Result<PathBuf> {
    let trash = trash_dir_for(src)?;
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let mut i = 0;
    loop {
        let candidate = if i == 0 { name.clone() } else { format!("{}.{}", name, i) };
        let info = trash.join("info").join(format!("{}.trashinfo", candidate));
        match fs::OpenOptions::new().write(true).create_new(true).open(&info) {
            Ok(mut f) => {
                writeln!(f, "[Trash Info]\nPath={}\nDeletionDate={}", url_encode_path(src), local_iso_time())?;
                f.sync_all()?;
                let dst = trash.join("files").join(&candidate);
                if let Err(e) = fs::rename(src, &dst) {
                    let _ = fs::remove_file(&info);
                    return Err(e);
                }
                return Ok(dst);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => i += 1,
            Err(e) => return Err(e),
        }
    }
}

fn trash_info_for(trashed: &Path) -> Option<PathBuf> {
    let name = trashed.file_name()?.to_string_lossy().into_owned();
    Some(trashed.parent()?.parent()?.join("info").join(format!("{}.trashinfo", name)))
}

fn copy_preserving(src: &Path, dst: &Path) -> std::io::Result<()> {
    let tmp = dst.with_file_name(format!(".{}.deduper-part", dst.file_name().unwrap_or_default().to_string_lossy()));
    fs::copy(src, &tmp)?;
    let f = fs::OpenOptions::new().write(true).open(&tmp)?;
    let md = fs::metadata(src)?;
    let _ = f.set_modified(md.modified()?);
    f.sync_all()?;
    drop(f);
    fs::set_permissions(&tmp, md.permissions())?;
    if !files_identical(src, &tmp)? {
        let _ = fs::remove_file(&tmp);
        return Err(std::io::Error::other("copy verification failed"));
    }
    fs::rename(&tmp, dst)
}

/// Rename, falling back to verified copy + unlink across filesystems.
pub fn move_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    if dst.symlink_metadata().is_ok() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", dst.display())));
    }
    if let Some(p) = dst.parent() {
        fs::create_dir_all(p)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            copy_preserving(src, dst)?;
            fs::remove_file(src)
        }
        Err(e) => Err(e),
    }
}

/// Re-check that the file is still the one we scanned.
fn unchanged(op: &PlanOp) -> Result<(), String> {
    let md = fs::symlink_metadata(&op.src).map_err(|e| format!("gone since the scan ({})", e))?;
    if !md.file_type().is_file() {
        return Err("no longer a regular file".into());
    }
    let mtime = md.mtime() * 1_000_000_000 + md.mtime_nsec();
    if md.len() != op.size || mtime != op.mtime_ns || md.ino() != op.ino {
        return Err("changed since the scan".into());
    }
    match fs::metadata(&op.keeper) {
        Ok(k) if k.is_file() => Ok(()),
        _ => Err("its keeper is missing, so this copy was kept".into()),
    }
}

pub fn execute(plan: &Plan, journal: &mut Journal, cancel: &AtomicBool, progress: &dyn Fn(usize, usize)) -> anyhow::Result<ExecReport> {
    if crate::cloud::is_cloud_plan(plan) {
        return crate::cloud::execute(plan, journal, cancel, progress);
    }
    let dest = match &plan.action {
        Action::MoveTo(d) if plan.dest_roots.is_empty() => Some(d.join(&plan.batch).to_string_lossy().into_owned()),
        Action::MoveTo(_) => Some(plan.dest_roots.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n")),
        _ => None,
    };
    journal.conn.execute("INSERT INTO batch(created, action, dest, state, bytes) VALUES(?1, ?2, ?3, 'running', 0)", params![now(), plan.action.key(), dest])?;
    let batch_id = journal.conn.last_insert_rowid();
    let mut rep = ExecReport { batch_id, ..Default::default() };
    // One MANIFEST.jsonl per batch folder (one per drive), opened on first use.
    let mut manifests: std::collections::HashMap<PathBuf, fs::File> = std::collections::HashMap::new();
    // Test hook: abort the process after N files, as a crash or power cut would.
    let crash_after: Option<usize> = std::env::var("DEDUPER_TEST_CRASH_AFTER").ok().and_then(|v| v.parse().ok());
    for (seq, op) in plan.ops.iter().enumerate() {
        if crash_after == Some(rep.done) {
            std::process::abort();
        }
        progress(seq, plan.ops.len());
        if cancel.load(Ordering::Relaxed) {
            rep.cancelled = true;
            break;
        }
        if let Err(why) = unchanged(op) {
            rep.skipped.push((op.src.clone(), why));
            continue;
        }
        if matches!(plan.action, Action::Delete | Action::Hardlink | Action::Symlink | Action::Reflink) {
            match files_identical(&op.src, &op.keeper) {
                Ok(true) => {}
                Ok(false) => {
                    rep.skipped.push((op.src.clone(), "not byte-identical to its keeper".into()));
                    continue;
                }
                Err(e) => {
                    rep.failed.push((op.src.clone(), e.to_string()));
                    continue;
                }
            }
        }
        let planned_dst = op.dst.clone().map(|p| p.to_string_lossy().into_owned());
        journal.conn.execute(
            "INSERT INTO op(batch, seq, src, dst, keeper, size, mtime, mode, state, exact) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'pending',?9)",
            params![
                batch_id,
                seq as i64,
                op.src.to_string_lossy(),
                planned_dst,
                op.keeper.to_string_lossy(),
                op.size as i64,
                op.mtime_ns,
                op.mode,
                op.exact as i64
            ],
        )?;
        let result: std::io::Result<Option<PathBuf>> = match &plan.action {
            Action::MoveTo(_) => {
                let dst = op.dst.clone().unwrap();
                move_file(&op.src, &dst).map(|_| Some(dst))
            }
            Action::Trash => trash_file(&op.src).map(Some),
            Action::Delete => fs::remove_file(&op.src).map(|_| None),
            Action::Reflink => reflink_replace(&op.src, &op.keeper, op.mode, op.mtime_ns).map(|_| None),
            Action::Hardlink | Action::Symlink => {
                let tmp = op.src.with_file_name(format!(".{}.deduper-link", op.src.file_name().unwrap_or_default().to_string_lossy()));
                let made = if plan.action == Action::Hardlink {
                    fs::hard_link(&op.keeper, &tmp)
                } else {
                    let target = fs::canonicalize(&op.keeper)?;
                    std::os::unix::fs::symlink(target, &tmp)
                };
                made.and_then(|_| fs::rename(&tmp, &op.src)).map(|_| None).inspect_err(|_| {
                    let _ = fs::remove_file(&tmp);
                })
            }
        };
        match result {
            Ok(dst) => {
                journal.conn.execute(
                    "UPDATE op SET state='done', dst=COALESCE(?3, dst) WHERE batch=?1 AND seq=?2",
                    params![batch_id, seq as i64, dst.as_ref().map(|d| d.to_string_lossy().into_owned())],
                )?;
                let batch_root = match (&plan.action, &dst) {
                    (Action::MoveTo(_), Some(d)) => {
                        d.ancestors().find(|a| a.file_name().map(|n| n == plan.batch.as_str()).unwrap_or(false)).map(|p| p.to_path_buf())
                    }
                    _ => None,
                };
                let manifest = batch_root.and_then(|root| {
                    if !manifests.contains_key(&root) {
                        let f = fs::OpenOptions::new().create(true).append(true).open(root.join("MANIFEST.jsonl")).ok()?;
                        manifests.insert(root.clone(), f);
                    }
                    manifests.get_mut(&root)
                });
                if let (Some(m), Some(d)) = (manifest, &dst) {
                    let line = serde_json::json!({
                        "original": op.src, "moved_to": d, "keeper": op.keeper, "size": op.size,
                        "mtime_ns": op.mtime_ns, "mode": op.mode, "exact": op.exact,
                    });
                    let _ = writeln!(m, "{}", line);
                }
                rep.done += 1;
                rep.bytes += op.size;
            }
            Err(e) => {
                journal.conn.execute("UPDATE op SET state='failed', error=?3 WHERE batch=?1 AND seq=?2", params![batch_id, seq as i64, e.to_string()])?;
                rep.failed.push((op.src.clone(), e.to_string()));
            }
        }
    }
    progress(plan.ops.len(), plan.ops.len());
    let state = if rep.cancelled || !rep.failed.is_empty() { "partial" } else { "done" };
    journal.conn.execute("UPDATE batch SET state=?2, bytes=?3 WHERE id=?1", params![batch_id, state, rep.bytes as i64])?;
    Ok(rep)
}

/// Replace `src` with a copy-on-write clone of `keeper` (FICLONE), keeping src's mode and mtime.
/// Fails cleanly (leaving src untouched) on file systems without clone support.
pub fn reflink_replace(src: &Path, keeper: &Path, mode: u32, mtime_ns: i64) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::AsRawFd;
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let tmp = src.with_file_name(format!(".{}.deduper-clone", src.file_name().unwrap_or_default().to_string_lossy()));
    let res = (|| -> std::io::Result<()> {
        let from = fs::File::open(keeper)?;
        let to = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        // SAFETY: both descriptors are open for the duration of the call.
        if unsafe { libc::ioctl(to.as_raw_fd(), FICLONE as _, from.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode & 0o7777))?;
        to.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(mtime_ns.max(0) as u64))?;
        to.sync_all()?;
        fs::rename(&tmp, src)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.map_err(|e| {
        if e.raw_os_error() == Some(libc::EOPNOTSUPP) || e.raw_os_error() == Some(libc::EXDEV) || e.raw_os_error() == Some(libc::EINVAL) {
            std::io::Error::new(e.kind(), "this file system does not support copy-on-write clones (use btrfs, XFS or bcachefs)")
        } else {
            e
        }
    })
}

impl Journal {
    /// Mark a batch moved into the staging folder as a pending permanent delete.
    pub fn mark_staged(&mut self, batch: i64) -> anyhow::Result<()> {
        self.conn.execute("UPDATE batch SET state='staged' WHERE id=?1", params![batch])?;
        Ok(())
    }

    /// Batches still waiting to be permanently deleted (the app closed during the undo window).
    pub fn staged_batches(&self) -> Vec<i64> {
        let Ok(mut st) = self.conn.prepare("SELECT id FROM batch WHERE state='staged' ORDER BY id") else { return vec![] };
        st.query_map([], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// Finish a staged delete: remove the staged files (each re-verified against its keeper) and
    /// record the batch as a permanent delete.
    pub fn finish_staged(&mut self, batch: i64) -> anyhow::Result<(usize, u64, Vec<(PathBuf, String)>)> {
        let r = self.empty_batch(batch)?;
        self.conn.execute("UPDATE batch SET action='delete', state=?2 WHERE id=?1", params![batch, if r.2.is_empty() { "done" } else { "partial" }])?;
        Ok(r)
    }
}

/// Remove a batch folder that holds nothing but folders and its MANIFEST.jsonl. Any other file
/// left inside keeps the folder (and that file) in place.
fn remove_empty_batch_folder(root: &Path) {
    fn prune(d: &Path) -> bool {
        let Ok(rd) = fs::read_dir(d) else { return false };
        let mut empty = true;
        for e in rd.flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => empty &= prune(&p),
                _ => empty = false,
            }
        }
        empty && fs::remove_dir(d).is_ok()
    }
    let m = root.join("MANIFEST.jsonl");
    let backup = fs::read(&m).ok();
    let _ = fs::remove_file(&m);
    if !prune(root) {
        if let Some(b) = backup {
            let _ = fs::write(&m, b);
        }
    }
}

pub fn undo(journal: &mut Journal, batch_id: i64) -> anyhow::Result<UndoReport> {
    let action: String = journal.conn.query_row("SELECT action FROM batch WHERE id=?1", params![batch_id], |r| r.get(0))?;
    if action == crate::cloud::ACTION_KEY {
        return crate::cloud::undo(journal, batch_id);
    }
    let ops: Vec<(i64, String, Option<String>, String, i64, u32)> = {
        let mut st = journal.conn.prepare("SELECT seq, src, dst, keeper, mtime, mode FROM op WHERE batch=?1 AND state='done' ORDER BY seq DESC")?;
        let rows = st.query_map(params![batch_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
        rows.flatten().collect()
    };
    // A crash between the move and its journal update leaves an op "pending" with the file
    // already at its destination: put it back too.
    if action == "move" {
        let pending: Vec<(i64, String, String)> = {
            let mut st = journal.conn.prepare("SELECT seq, src, dst FROM op WHERE batch=?1 AND state='pending' AND dst IS NOT NULL")?;
            let rows = st.query_map(params![batch_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.flatten().collect()
        };
        let mut recovered = 0usize;
        for (seq, src, dst) in pending {
            let (src, dst) = (PathBuf::from(src), PathBuf::from(dst));
            if src.symlink_metadata().is_err() && dst.is_file() && move_file(&dst, &src).is_ok() {
                recovered += 1;
            }
            journal.conn.execute("UPDATE op SET state='undone' WHERE batch=?1 AND seq=?2", params![batch_id, seq])?;
        }
        let _ = recovered;
    }
    let mut rep = UndoReport::default();
    for (seq, src, dst, keeper, mtime, mode) in ops {
        let src = PathBuf::from(src);
        let res: Result<(), String> = match action.as_str() {
            "move" | "trash" => {
                let dst = PathBuf::from(dst.unwrap_or_default());
                if src.symlink_metadata().is_ok() {
                    Err("a file already exists at the original location".into())
                } else if dst.symlink_metadata().is_err() {
                    Err(if action == "trash" { "no longer in the Trash".into() } else { "no longer in dupes-found".into() })
                } else {
                    move_file(&dst, &src).map_err(|e| e.to_string()).map(|_| {
                        if action == "trash" {
                            if let Some(info) = trash_info_for(&dst) {
                                let _ = fs::remove_file(info);
                            }
                        }
                    })
                }
            }
            "hardlink" | "symlink" | "reflink" => {
                // Restore an independent copy with the original mode and mtime.
                let keeper = PathBuf::from(keeper);
                let tmp = src.with_file_name(format!(".{}.deduper-restore", src.file_name().unwrap_or_default().to_string_lossy()));
                (|| -> std::io::Result<()> {
                    fs::copy(&keeper, &tmp)?;
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
                    let f = fs::OpenOptions::new().write(true).open(&tmp)?;
                    let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(mtime.max(0) as u64);
                    f.set_modified(t)?;
                    f.sync_all()?;
                    fs::rename(&tmp, &src)
                })()
                .map_err(|e| {
                    let _ = fs::remove_file(&tmp);
                    e.to_string()
                })
            }
            _ => Err("permanent deletes cannot be undone".into()),
        };
        match res {
            Ok(()) => {
                journal.conn.execute("UPDATE op SET state='undone' WHERE batch=?1 AND seq=?2", params![batch_id, seq])?;
                rep.restored += 1;
            }
            Err(e) => rep.skipped.push((src, e)),
        }
    }
    let state = if rep.skipped.is_empty() { "undone" } else { "partially undone" };
    journal.conn.execute("UPDATE batch SET state=?2 WHERE id=?1", params![batch_id, state])?;
    // A fully undone move leaves only empty folders and the manifest behind: tidy them away.
    if action == "move" && rep.skipped.is_empty() {
        let dest: Option<String> = journal.conn.query_row("SELECT dest FROM batch WHERE id=?1", params![batch_id], |r| r.get(0)).ok().flatten();
        for root in dest.unwrap_or_default().lines().filter(|l| !l.is_empty()) {
            remove_empty_batch_folder(Path::new(root));
        }
    }
    Ok(rep)
}
