//! Tidy up: empty folders, zero-byte files and broken symlinks. Found by a plain walk of the
//! roots (same exclusions as a scan) and removed only to the Trash, through the journal, so every
//! removal can be undone.
use crate::exec::{trash_file, ExecReport, Journal};
use crate::model::ScanOptions;
use crate::scan::{build_globset, SYSTEM_PATHS};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TidyKind {
    EmptyFolder,
    EmptyFile,
    BrokenLink,
}

impl TidyKind {
    pub fn label(self) -> &'static str {
        match self {
            TidyKind::EmptyFolder => "Empty folder",
            TidyKind::EmptyFile => "Empty file",
            TidyKind::BrokenLink => "Broken link",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TidyItem {
    pub path: PathBuf,
    pub kind: TidyKind,
    /// For broken links: where the link points.
    pub target: Option<PathBuf>,
}

pub fn find(opts: &ScanOptions) -> Vec<TidyItem> {
    let ex = build_globset(&opts.excludes);
    let mut out = Vec::new();
    for r in &opts.roots {
        if r.reference {
            continue; // protected folders are never changed
        }
        let dev = fs::metadata(&r.path).map(|m| m.dev()).unwrap_or(0);
        walk(&r.path, true, dev, opts, &ex, &mut out);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Returns true when `dir` holds nothing but (recursively) empty folders.
fn walk(dir: &Path, is_root: bool, dev: u64, opts: &ScanOptions, ex: &globset::GlobSet, out: &mut Vec<TidyItem>) -> bool {
    if SYSTEM_PATHS.iter().any(|s| dir.starts_with(s)) {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else { return false };
    let mut empty = true;
    let mut child_dirs: Vec<PathBuf> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name();
        let hidden = name.to_string_lossy().starts_with('.');
        if ex.is_match(&p) || (hidden && !opts.include_hidden) {
            empty = false; // something we don't look at: never call the folder empty
            continue;
        }
        let Ok(md) = fs::symlink_metadata(&p) else {
            empty = false;
            continue;
        };
        let ft = md.file_type();
        if ft.is_symlink() {
            empty = false;
            if fs::metadata(&p).is_err() {
                out.push(TidyItem { path: p.clone(), kind: TidyKind::BrokenLink, target: fs::read_link(&p).ok() });
            }
        } else if ft.is_dir() {
            if opts.stay_on_filesystem && md.dev() != dev {
                empty = false;
                continue;
            }
            if walk(&p, false, dev, opts, ex, out) {
                child_dirs.push(p);
            } else {
                empty = false;
            }
        } else if ft.is_file() {
            empty = false;
            if md.len() == 0 {
                out.push(TidyItem { path: p, kind: TidyKind::EmptyFile, target: None });
            }
        } else {
            empty = false;
        }
    }
    if empty && !is_root {
        // Report only the top-most empty folder.
        return true;
    }
    for d in child_dirs {
        out.push(TidyItem { path: d, kind: TidyKind::EmptyFolder, target: None });
    }
    false
}

/// Still what it was when found?
fn still(item: &TidyItem) -> Result<(), String> {
    let md = fs::symlink_metadata(&item.path).map_err(|_| "gone since the scan".to_string())?;
    match item.kind {
        TidyKind::EmptyFile if md.file_type().is_file() && md.len() == 0 => Ok(()),
        TidyKind::BrokenLink if md.file_type().is_symlink() && fs::metadata(&item.path).is_err() => Ok(()),
        TidyKind::EmptyFolder if md.is_dir() && dir_is_empty_tree(&item.path) => Ok(()),
        _ => Err("changed since the scan".into()),
    }
}

fn dir_is_empty_tree(d: &Path) -> bool {
    match fs::read_dir(d) {
        Ok(rd) => rd.flatten().all(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false) && dir_is_empty_tree(&e.path())),
        Err(_) => false,
    }
}

/// Move the items to the Trash as one journalled batch (undo restores them).
pub fn trash(items: &[TidyItem], journal: &mut Journal) -> anyhow::Result<ExecReport> {
    journal.conn.execute("INSERT INTO batch(created, action, dest, state, bytes) VALUES(strftime('%s','now'), 'trash', NULL, 'running', 0)", [])?;
    let batch_id = journal.conn.last_insert_rowid();
    let mut rep = ExecReport { batch_id, ..Default::default() };
    for (seq, it) in items.iter().enumerate() {
        if let Err(why) = still(it) {
            rep.skipped.push((it.path.clone(), why));
            continue;
        }
        journal.conn.execute(
            "INSERT INTO op(batch, seq, src, dst, keeper, size, mtime, mode, state, exact) VALUES(?1,?2,?3,NULL,'',0,0,0,'pending',0)",
            params![batch_id, seq as i64, it.path.to_string_lossy()],
        )?;
        match trash_file(&it.path) {
            Ok(dst) => {
                journal.conn.execute("UPDATE op SET state='done', dst=?3 WHERE batch=?1 AND seq=?2", params![batch_id, seq as i64, dst.to_string_lossy()])?;
                rep.done += 1;
            }
            Err(e) => {
                journal.conn.execute("UPDATE op SET state='failed', error=?3 WHERE batch=?1 AND seq=?2", params![batch_id, seq as i64, e.to_string()])?;
                rep.failed.push((it.path.clone(), e.to_string()));
            }
        }
    }
    let state = if rep.failed.is_empty() { "done" } else { "partial" };
    journal.conn.execute("UPDATE batch SET state=?2 WHERE id=?1", params![batch_id, state])?;
    Ok(rep)
}
