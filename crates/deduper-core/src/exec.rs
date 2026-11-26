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
    conn: Connection,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchInfo {
    pub id: i64,
    pub created: i64,
    pub action: String,
    pub dest: Option<String>,
    pub state: String,
    pub ops_done: i64,
    pub bytes: i64,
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
        // Anything still "running" was interrupted by a crash or power loss.
        conn.execute("UPDATE batch SET state='interrupted' WHERE state='running'", [])?;
        Ok(Journal { conn })
    }

    pub fn batches(&self, limit: usize) -> Vec<BatchInfo> {
        let mut st = match self.conn.prepare(
            "SELECT b.id, b.created, b.action, b.dest, b.state, b.bytes,
                    (SELECT COUNT(*) FROM op WHERE op.batch=b.id AND op.state IN ('done','undone'))
             FROM batch b ORDER BY b.id DESC LIMIT ?1",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map(params![limit as i64], |r| {
            Ok(BatchInfo { id: r.get(0)?, created: r.get(1)?, action: r.get(2)?, dest: r.get(3)?, state: r.get(4)?, bytes: r.get(5)?, ops_done: r.get(6)? })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    pub fn last_undoable(&self) -> Option<i64> {
        self.conn
            .query_row("SELECT id FROM batch WHERE state IN ('done','interrupted','partial') AND action != 'delete' ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }
}

/// Find (or create) the freedesktop trash for a path: home trash on the same filesystem,
/// otherwise `$topdir/.Trash-$uid` on the file's own volume.
pub fn trash_dir_for(src: &Path) -> std::io::Result<PathBuf> {
    let dev = fs::metadata(src)?.dev();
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
    let dest = match &plan.action {
        Action::MoveTo(d) => Some(d.join(&plan.batch).to_string_lossy().into_owned()),
        _ => None,
    };
    journal.conn.execute(
        "INSERT INTO batch(created, action, dest, state, bytes) VALUES(?1, ?2, ?3, 'running', 0)",
        params![now(), plan.action.key(), dest],
    )?;
    let batch_id = journal.conn.last_insert_rowid();
    let mut rep = ExecReport { batch_id, ..Default::default() };
    let mut manifest = match &plan.action {
        Action::MoveTo(d) => {
            let dir = d.join(&plan.batch);
            fs::create_dir_all(&dir)?;
            Some(fs::OpenOptions::new().create(true).append(true).open(dir.join("MANIFEST.jsonl"))?)
        }
        _ => None,
    };
    for (seq, op) in plan.ops.iter().enumerate() {
        progress(seq, plan.ops.len());
        if cancel.load(Ordering::Relaxed) {
            rep.cancelled = true;
            break;
        }
        if let Err(why) = unchanged(op) {
            rep.skipped.push((op.src.clone(), why));
            continue;
        }
        if matches!(plan.action, Action::Delete | Action::Hardlink | Action::Symlink) {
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
            "INSERT INTO op(batch, seq, src, dst, keeper, size, mtime, mode, state) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'pending')",
            params![batch_id, seq as i64, op.src.to_string_lossy(), planned_dst, op.keeper.to_string_lossy(), op.size as i64, op.mtime_ns, op.mode],
        )?;
        let result: std::io::Result<Option<PathBuf>> = match &plan.action {
            Action::MoveTo(_) => {
                let dst = op.dst.clone().unwrap();
                move_file(&op.src, &dst).map(|_| Some(dst))
            }
            Action::Trash => trash_file(&op.src).map(Some),
            Action::Delete => fs::remove_file(&op.src).map(|_| None),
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
                if let (Some(m), Some(d)) = (manifest.as_mut(), &dst) {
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

pub fn undo(journal: &mut Journal, batch_id: i64) -> anyhow::Result<UndoReport> {
    let action: String = journal.conn.query_row("SELECT action FROM batch WHERE id=?1", params![batch_id], |r| r.get(0))?;
    let ops: Vec<(i64, String, Option<String>, String, i64, u32)> = {
        let mut st = journal.conn.prepare("SELECT seq, src, dst, keeper, mtime, mode FROM op WHERE batch=?1 AND state='done' ORDER BY seq DESC")?;
        let rows = st.query_map(params![batch_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
        rows.flatten().collect()
    };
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
            "hardlink" | "symlink" => {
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
    Ok(rep)
}
