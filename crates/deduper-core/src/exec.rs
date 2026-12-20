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
use std::time::{Duration, Instant};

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
    /// Operations taken up before the run ended: `plan.ops[reached..]` were never attempted
    /// (only fewer than all when cancelled), so their files are untouched.
    pub reached: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct UndoReport {
    pub restored: usize,
    pub skipped: Vec<(PathBuf, String)>,
}

/// Operations whose "pending" rows are written (and synced) together before their files change.
const CHUNK: usize = 256;
/// Within a chunk, outcomes are recorded at least this often.
const RECORD_EVERY: Duration = Duration::from_secs(2);

enum Outcome {
    Done(Option<PathBuf>),
    Failed(String),
    /// Skipped, or never reached (cancel): the file was not touched, so its row is dropped.
    NotDone,
}

/// Commit a run of outcomes in one transaction.
fn record_outcomes(journal: &mut Journal, batch: i64, outcomes: &mut Vec<(usize, Outcome)>) -> rusqlite::Result<()> {
    if outcomes.is_empty() {
        return Ok(());
    }
    let tx = journal.conn.transaction()?;
    {
        let mut done = tx.prepare_cached("UPDATE op SET state='done', dst=COALESCE(?3, dst) WHERE batch=?1 AND seq=?2")?;
        let mut failed = tx.prepare_cached("UPDATE op SET state='failed', error=?3 WHERE batch=?1 AND seq=?2")?;
        let mut dropped = tx.prepare_cached("DELETE FROM op WHERE batch=?1 AND seq=?2 AND state='pending'")?;
        for (seq, o) in outcomes.drain(..) {
            match o {
                Outcome::Done(dst) => done.execute(params![batch, seq as i64, dst.map(|d| d.to_string_lossy().into_owned())])?,
                Outcome::Failed(e) => failed.execute(params![batch, seq as i64, e])?,
                Outcome::NotDone => dropped.execute(params![batch, seq as i64])?,
            };
        }
    }
    tx.commit()
}

/// Set many ops of a batch to one state in a single transaction.
fn mark_ops(journal: &mut Journal, batch: i64, seqs: &mut Vec<i64>, state: &str) -> rusqlite::Result<()> {
    if seqs.is_empty() {
        return Ok(());
    }
    let tx = journal.conn.transaction()?;
    {
        let mut st = tx.prepare_cached("UPDATE op SET state=?3 WHERE batch=?1 AND seq=?2")?;
        for seq in seqs.drain(..) {
            st.execute(params![batch, seq, state])?;
        }
    }
    tx.commit()
}

/// A file trashed from `src` (found by inode in the trash of its drive).
fn find_in_trash(src: &Path, ino: u64) -> Option<PathBuf> {
    use std::os::unix::fs::DirEntryExt;
    let trash = trash_dir_for(src.parent()?).ok()?;
    let name = src.file_name()?.to_string_lossy().into_owned();
    let numbered = format!("{}.", name);
    fs::read_dir(trash_files(&trash))
        .ok()?
        .flatten()
        .find(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (n == name || n.starts_with(&numbered)) && e.ino() == ino
        })
        .map(|e| e.path())
}

/// Settle ops a crash left "pending": a change that reached the disk becomes "done" (so undo puts
/// it back), one that never happened loses its row. Undecidable ones stay pending.
fn reconcile_pending(journal: &mut Journal, batch: i64, action: &str) -> anyhow::Result<()> {
    let rows: Vec<(i64, String, Option<String>, String, Option<i64>)> = {
        let mut st = journal.conn.prepare("SELECT seq, src, dst, keeper, ino FROM op WHERE batch=?1 AND state='pending'")?;
        let rows = st.query_map(params![batch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        rows.flatten().collect()
    };
    if rows.is_empty() {
        return Ok(());
    }
    enum V {
        Done(Option<PathBuf>),
        NotDone,
        Unknown,
    }
    let tx = journal.conn.transaction()?;
    for (seq, src, dst, keeper, ino) in rows {
        let src = PathBuf::from(src);
        let here = src.symlink_metadata().ok();
        let v = match action {
            "move" => match (&here, &dst) {
                (Some(_), _) => V::NotDone,
                (None, Some(d)) if Path::new(d).symlink_metadata().is_ok() => V::Done(None),
                _ => V::Unknown,
            },
            "trash" => match (&here, &dst, ino) {
                (Some(_), d, _) => {
                    if let Some(d) = d {
                        release_orphan_info(&src, Path::new(d));
                    }
                    V::NotDone
                }
                (None, Some(d), _) if Path::new(d).symlink_metadata().is_ok() => V::Done(None),
                (None, _, Some(i)) => find_in_trash(&src, i as u64).map(|p| V::Done(Some(p))).unwrap_or(V::Unknown),
                _ => V::Unknown,
            },
            // Not undoable, but the history should count what was removed.
            "delete" => {
                if here.is_some() {
                    V::NotDone
                } else {
                    V::Done(None)
                }
            }
            "hardlink" => match (&here, fs::metadata(&keeper)) {
                (Some(s), Ok(k)) if s.dev() == k.dev() && s.ino() == k.ino() => V::Done(None),
                (Some(_), _) => V::NotDone,
                _ => V::Unknown,
            },
            "symlink" => match &here {
                Some(s) if s.file_type().is_symlink() => V::Done(None),
                Some(_) => V::NotDone,
                None => V::Unknown,
            },
            // A clone cannot be told from the original, and both hold the same bytes (they were
            // compared first): nothing to restore either way.
            "reflink" => V::NotDone,
            _ => V::Unknown,
        };
        match v {
            V::Done(d) => {
                tx.execute(
                    "UPDATE op SET state='done', dst=COALESCE(?3, dst) WHERE batch=?1 AND seq=?2",
                    params![batch, seq, d.map(|d| d.to_string_lossy().into_owned())],
                )?;
            }
            V::NotDone => {
                tx.execute("DELETE FROM op WHERE batch=?1 AND seq=?2", params![batch, seq])?;
            }
            V::Unknown => {}
        }
    }
    tx.commit()?;
    Ok(())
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
        // Added in 0.2.6: lets a crash-interrupted trash be found again by inode.
        let _ = conn.execute("ALTER TABLE op ADD COLUMN ino INTEGER", []);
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
        let mut emptied: Vec<i64> = Vec::new();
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
            if let Err(e) = fs::remove_file(&dst) {
                mark_ops(self, batch, &mut emptied, "emptied")?;
                return Err(e.into());
            }
            emptied.push(seq);
            if emptied.len() >= CHUNK {
                mark_ops(self, batch, &mut emptied, "emptied")?;
            }
            deleted += 1;
            freed += size;
            // Tidy now-empty folders up to the batch folder.
            for dir in dst.ancestors().skip(1) {
                if roots.iter().any(|r| r.starts_with(dir) && r != dir) || fs::remove_dir(dir).is_err() {
                    break;
                }
            }
        }
        mark_ops(self, batch, &mut emptied, "emptied")?;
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

/// The folder trashed files go in: `files` in a freedesktop Trash, the Trash itself on macOS.
fn trash_files(trash: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        trash.to_path_buf()
    } else {
        trash.join("files")
    }
}

/// The Finder's Trash for a path: `~/.Trash` for the home drive, otherwise `.Trashes/$uid` at the
/// top of the file's own volume. Finder lists both; files moved in by hand carry no "Put Back"
/// record, so Deduper's own Undo is the way to restore them.
#[cfg(target_os = "macos")]
pub fn trash_dir_for(src: &Path) -> std::io::Result<PathBuf> {
    let dev = fs::symlink_metadata(src)?.dev();
    if let Some(home) = crate::paths::home() {
        let t = home.join(".Trash");
        if fs::metadata(&home).map(|m| m.dev() == dev).unwrap_or(false) {
            fs::create_dir_all(&t)?;
            return Ok(t);
        }
    }
    let t = crate::paths::mount_root(src).join(".Trashes").join(unsafe { libc::getuid() }.to_string());
    fs::create_dir_all(&t)?;
    Ok(t)
}

/// Find (or create) the freedesktop trash for a path: home trash on the same filesystem,
/// otherwise `$topdir/.Trash-$uid` on the file's own volume.
#[cfg(not(target_os = "macos"))]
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
    let slot = reserve_trash(src)?;
    if let Some(info) = &slot.info {
        fs::File::open(info)?.sync_all()?;
    }
    slot.fill(src)
}

/// A name taken in the Trash: its `.trashinfo` is written (not yet synced) and `dst` is where the
/// file goes. The info file is the reservation, so names never collide. macOS keeps no info file:
/// the name is held in `TAKEN` until the file is in.
struct TrashSlot {
    info: Option<PathBuf>,
    dst: PathBuf,
}

/// Trash names reserved by this process and not yet filled (macOS).
static TAKEN: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

impl TrashSlot {
    /// Move the file in; on failure the reservation is released.
    fn fill(self, src: &Path) -> std::io::Result<PathBuf> {
        match fs::rename(src, &self.dst) {
            Ok(()) => {
                self.untake();
                Ok(self.dst)
            }
            Err(e) => {
                self.release();
                Err(e)
            }
        }
    }

    fn release(self) {
        if let Some(info) = &self.info {
            let _ = fs::remove_file(info);
        }
        self.untake();
    }

    fn untake(&self) {
        if self.info.is_none() {
            TAKEN.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p != &self.dst);
        }
    }
}

fn reserve_trash(src: &Path) -> std::io::Result<TrashSlot> {
    let trash = trash_dir_for(src)?;
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let mut i = 0;
    loop {
        let candidate = if i == 0 { name.clone() } else { format!("{}.{}", name, i) };
        if cfg!(target_os = "macos") {
            let dst = trash.join(&candidate);
            let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
            if dst.symlink_metadata().is_err() && !taken.contains(&dst) {
                taken.push(dst.clone());
                return Ok(TrashSlot { info: None, dst });
            }
            i += 1;
            continue;
        }
        let info = trash.join("info").join(format!("{}.trashinfo", candidate));
        match fs::OpenOptions::new().write(true).create_new(true).open(&info) {
            Ok(mut f) => {
                if let Err(e) = writeln!(f, "[Trash Info]\nPath={}\nDeletionDate={}", url_encode_path(src), local_iso_time()) {
                    let _ = fs::remove_file(&info);
                    return Err(e);
                }
                return Ok(TrashSlot { info: Some(info), dst: trash.join("files").join(&candidate) });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => i += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Make freshly written `.trashinfo` files durable: one `syncfs` per Trash drive instead of an
/// fsync per file (falls back to per-file fsync where syncfs fails).
fn sync_trash_infos(slots: &[&TrashSlot]) {
    let mut dirs: Vec<&Path> = slots.iter().filter_map(|s| s.info.as_deref()?.parent()).collect();
    dirs.sort();
    dirs.dedup();
    for dir in dirs {
        let synced = crate::sys::sync_file_system(dir);
        if !synced {
            for info in slots.iter().filter_map(|s| s.info.as_deref()).filter(|i| i.parent() == Some(dir)) {
                if let Ok(f) = fs::File::open(info) {
                    let _ = f.sync_all();
                }
            }
        }
    }
}

/// Remove the `.trashinfo` reserved for `src` at `dst` when the file never got there.
fn release_orphan_info(src: &Path, dst: &Path) {
    if dst.symlink_metadata().is_ok() {
        return;
    }
    if let Some(info) = trash_info_for(dst) {
        let ours = fs::read_to_string(&info).map(|t| t.lines().any(|l| l == format!("Path={}", url_encode_path(src)))).unwrap_or(false);
        if ours {
            let _ = fs::remove_file(info);
        }
    }
}

fn trash_info_for(trashed: &Path) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return None;
    }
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
    let mut rep = ExecReport { batch_id, reached: plan.ops.len(), ..Default::default() };
    // One MANIFEST.jsonl per batch folder (one per drive), opened on first use.
    let mut manifests: std::collections::HashMap<PathBuf, fs::File> = std::collections::HashMap::new();
    // Test hook: abort the process right after the Nth file is changed and before the journal
    // records it, as a crash or power cut at the worst moment would.
    let crash_after: Option<usize> = std::env::var("DEDUPER_TEST_CRASH_AFTER").ok().and_then(|v| v.parse().ok());
    // Journal writes are grouped so a large batch costs a few disk syncs, not several per file:
    // the "pending" rows of a whole chunk are committed before any of its files is touched, and
    // the outcomes are committed together afterwards. A crash in between leaves rows "pending";
    // `undo` settles them against the disk first (`reconcile_pending`).
    let mut start = 0;
    while start < plan.ops.len() && !rep.cancelled {
        let end = (start + CHUNK).min(plan.ops.len());
        // Trash: take every name and write every .trashinfo of the chunk first, then sync them once,
        // before the journal rows (which carry the destinations) and before any file moves.
        let mut slots: Vec<Option<std::io::Result<TrashSlot>>> = (start..end).map(|_| None).collect();
        if plan.action == Action::Trash {
            for (k, op) in plan.ops[start..end].iter().enumerate() {
                if !cancel.load(Ordering::Relaxed) && unchanged(op).is_ok() {
                    slots[k] = Some(reserve_trash(&op.src));
                }
            }
            sync_trash_infos(&slots.iter().filter_map(|s| s.as_ref().and_then(|r| r.as_ref().ok())).collect::<Vec<_>>());
        }
        {
            let tx = journal.conn.transaction()?;
            {
                let mut st = tx.prepare_cached(
                    "INSERT INTO op(batch, seq, src, dst, keeper, size, mtime, mode, state, exact, ino) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'pending',?9,?10)",
                )?;
                for (seq, op) in plan.ops.iter().enumerate().take(end).skip(start) {
                    let dst = match &slots[seq - start] {
                        Some(Ok(slot)) => Some(&slot.dst),
                        _ => op.dst.as_ref(),
                    };
                    st.execute(params![
                        batch_id,
                        seq as i64,
                        op.src.to_string_lossy(),
                        dst.map(|p| p.to_string_lossy().into_owned()),
                        op.keeper.to_string_lossy(),
                        op.size as i64,
                        op.mtime_ns,
                        op.mode,
                        op.exact as i64,
                        op.ino as i64
                    ])?;
                }
            }
            tx.commit()?;
        }
        let mut outcomes: Vec<(usize, Outcome)> = Vec::with_capacity(end - start);
        let mut last_record = Instant::now();
        for (seq, op) in plan.ops.iter().enumerate().take(end).skip(start) {
            progress(seq, plan.ops.len());
            if cancel.load(Ordering::Relaxed) {
                rep.cancelled = true;
                rep.reached = seq;
                outcomes.extend((seq..end).map(|s| (s, Outcome::NotDone)));
                break;
            }
            if let Err(why) = unchanged(op) {
                rep.skipped.push((op.src.clone(), why));
                outcomes.push((seq, Outcome::NotDone));
                continue;
            }
            if matches!(plan.action, Action::Delete | Action::Hardlink | Action::Symlink | Action::Reflink) {
                match files_identical(&op.src, &op.keeper) {
                    Ok(true) => {}
                    Ok(false) => {
                        rep.skipped.push((op.src.clone(), "not byte-identical to its keeper".into()));
                        outcomes.push((seq, Outcome::NotDone));
                        continue;
                    }
                    Err(e) => {
                        rep.failed.push((op.src.clone(), e.to_string()));
                        outcomes.push((seq, Outcome::NotDone));
                        continue;
                    }
                }
            }
            let result: std::io::Result<Option<PathBuf>> = match &plan.action {
                Action::MoveTo(_) => {
                    let dst = op.dst.clone().unwrap();
                    move_file(&op.src, &dst).map(|_| Some(dst))
                }
                Action::Trash => match slots[seq - start].take() {
                    Some(Ok(slot)) => slot.fill(&op.src).map(Some),
                    Some(Err(e)) => Err(e),
                    // Changed between reserving and now: re-checked above, so not reached.
                    None => trash_file(&op.src).map(Some),
                },
                Action::Delete => fs::remove_file(&op.src).map(|_| None),
                Action::Reflink => reflink_replace(&op.src, &op.keeper, op.mode, op.mtime_ns).map(|_| None),
                Action::Hardlink | Action::Symlink => {
                    let tmp = op.src.with_file_name(format!(".{}.deduper-link", op.src.file_name().unwrap_or_default().to_string_lossy()));
                    let made = if plan.action == Action::Hardlink {
                        fs::hard_link(&op.keeper, &tmp)
                    } else {
                        fs::canonicalize(&op.keeper).and_then(|target| std::os::unix::fs::symlink(target, &tmp))
                    };
                    made.and_then(|_| fs::rename(&tmp, &op.src)).map(|_| None).inspect_err(|_| {
                        let _ = fs::remove_file(&tmp);
                    })
                }
            };
            match result {
                Ok(dst) => {
                    if crash_after == Some(rep.done + 1) {
                        std::process::abort();
                    }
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
                    outcomes.push((seq, Outcome::Done(dst)));
                }
                Err(e) => {
                    rep.failed.push((op.src.clone(), e.to_string()));
                    outcomes.push((seq, Outcome::Failed(e.to_string())));
                }
            }
            // Slow operations (large copies across drives) still get recorded every few seconds.
            if last_record.elapsed() >= RECORD_EVERY {
                record_outcomes(journal, batch_id, &mut outcomes)?;
                last_record = Instant::now();
            }
        }
        // Names reserved for files that were skipped or never reached.
        for slot in slots.into_iter().flatten().flatten() {
            slot.release();
        }
        record_outcomes(journal, batch_id, &mut outcomes)?;
        start = end;
    }
    progress(plan.ops.len(), plan.ops.len());
    let state = if rep.cancelled || !rep.failed.is_empty() { "partial" } else { "done" };
    journal.conn.execute("UPDATE batch SET state=?2, bytes=?3 WHERE id=?1", params![batch_id, state, rep.bytes as i64])?;
    Ok(rep)
}

/// Replace `src` with a copy-on-write clone of `keeper` (FICLONE; clonefile on macOS), keeping src's mode and mtime.
/// Fails cleanly (leaving src untouched) on file systems without clone support.
pub fn reflink_replace(src: &Path, keeper: &Path, mode: u32, mtime_ns: i64) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = src.with_file_name(format!(".{}.deduper-clone", src.file_name().unwrap_or_default().to_string_lossy()));
    let res = (|| -> std::io::Result<()> {
        let to = crate::sys::clone_into(keeper, &tmp)?;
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
            std::io::Error::new(e.kind(), format!("this file system does not support copy-on-write clones (use {})", crate::sys::CLONE_FILE_SYSTEMS))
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
    // A crash can leave ops "pending" whose files already changed: settle them first. (Not while
    // another process may still be running the batch.)
    let state: String = journal.conn.query_row("SELECT state FROM batch WHERE id=?1", params![batch_id], |r| r.get(0))?;
    if state != "running" {
        reconcile_pending(journal, batch_id, &action)?;
    }
    let ops: Vec<(i64, String, Option<String>, String, i64, u32)> = {
        let mut st = journal.conn.prepare("SELECT seq, src, dst, keeper, mtime, mode FROM op WHERE batch=?1 AND state='done' ORDER BY seq DESC")?;
        let rows = st.query_map(params![batch_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
        rows.flatten().collect()
    };
    let mut rep = UndoReport::default();
    // Journal updates are committed in groups; a crash before one lands leaves restored files
    // marked "done", and the next undo recognizes them below.
    let mut undone: Vec<i64> = Vec::new();
    for (seq, src, dst, keeper, mtime, mode) in ops {
        let src = PathBuf::from(src);
        let res: Result<(), String> = match action.as_str() {
            "move" | "trash" => {
                let dst = PathBuf::from(dst.unwrap_or_default());
                if src.symlink_metadata().is_ok() && dst.symlink_metadata().is_err() {
                    Ok(()) // already put back (an undo interrupted before its journal update)
                } else if src.symlink_metadata().is_ok() {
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
                undone.push(seq);
                rep.restored += 1;
                if undone.len() >= CHUNK {
                    mark_ops(journal, batch_id, &mut undone, "undone")?;
                }
            }
            Err(e) => rep.skipped.push((src, e)),
        }
    }
    mark_ops(journal, batch_id, &mut undone, "undone")?;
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
