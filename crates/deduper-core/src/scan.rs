//! Parallel directory walker. Reads metadata only: a file's type comes from its extension. The
//! first bytes are read only for files whose extension says nothing, and only when the scan picks
//! files by type. Files that turn out to have a same-size twin are typed by their first bytes
//! later, when the exact pipeline reads them anyway (see `exact::partial_read`).
use crate::category;
use crate::model::{Category, FileEntry, ScanOptions};
use globset::{Glob, GlobSet, GlobSetBuilder};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Paths that are never scanned, whatever the user picks.
pub const SYSTEM_PATHS: &[&str] = &["/proc", "/sys", "/dev", "/run", "/boot", "/snap", "/lost+found"];

pub struct Walker<'a> {
    opts: &'a ScanOptions,
    excludes: GlobSet,
    cancel: &'a AtomicBool,
    pub seen: AtomicU64,
    pub bytes: AtomicU64,
    out: Mutex<Vec<FileEntry>>,
    errors: Mutex<Vec<(PathBuf, String)>>,
    visited_dirs: Mutex<HashSet<(u64, u64)>>,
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
            placeholders: Default::default(),
            sniff_unknown: !opts.categories.is_empty() || opts.modes.photos || opts.modes.music || opts.modes.videos || opts.modes.documents,
        }
    }

    /// Count of online-only cloud placeholders skipped (shared so it survives `run`).
    pub fn placeholders_handle(&self) -> std::sync::Arc<AtomicU64> {
        self.placeholders.clone()
    }

    pub fn run(self, on_progress: &(dyn Fn(u64, u64) + Sync)) -> (Vec<FileEntry>, Vec<(PathBuf, String)>) {
        // Nested roots: a file reachable from two roots is listed once, under the deepest root.
        let mut roots: Vec<(usize, PathBuf)> = self.opts.roots.iter().enumerate().filter_map(|(i, r)| fs::canonicalize(&r.path).ok().map(|p| (i, p))).collect();
        // The same folder given twice (e.g. once as normal, once as protected) is scanned once,
        // and protected wins.
        roots.sort_by(|a, b| a.1.cmp(&b.1).then(self.opts.roots[b.0].reference.cmp(&self.opts.roots[a.0].reference)));
        roots.dedup_by(|a, b| a.1 == b.1);
        roots.sort_by_key(|(_, p)| std::cmp::Reverse(p.components().count()));
        let claimed: Vec<PathBuf> = roots.iter().map(|(_, p)| p.clone()).collect();
        roots.par_iter().for_each(|(idx, path)| {
            let skip: Vec<&PathBuf> = claimed.iter().filter(|c| *c != path && c.starts_with(path)).collect();
            match fs::metadata(path) {
                Ok(md) if md.is_dir() => self.walk_dir(path, *idx, md.dev(), &skip, on_progress),
                Ok(md) if md.is_file() => self.visit_file(path, *idx, &md),
                Ok(_) => {}
                Err(e) => self.errors.lock().unwrap().push((path.clone(), e.to_string())),
            }
        });
        let mut files = self.out.into_inner().unwrap();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        // A path can only be listed once even if roots overlap through symlinks.
        files.dedup_by(|a, b| a.path == b.path);
        (files, self.errors.into_inner().unwrap())
    }

    fn excluded(&self, path: &Path) -> bool {
        if SYSTEM_PATHS.iter().any(|s| path == Path::new(s) || path.starts_with(s)) {
            return true;
        }
        self.excludes.is_match(path)
    }

    fn walk_dir(&self, dir: &Path, root: usize, dev: u64, skip: &[&PathBuf], on_progress: &(dyn Fn(u64, u64) + Sync)) {
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        let rd = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(e) => {
                self.errors.lock().unwrap().push((dir.to_path_buf(), e.to_string()));
                return;
            }
        };
        let mut subdirs = Vec::new();
        for ent in rd.flatten() {
            let path = ent.path();
            let name = ent.file_name();
            if !self.opts.include_hidden && name.to_string_lossy().starts_with('.') {
                continue;
            }
            if self.excluded(&path) || skip.iter().any(|s| path == **s) {
                continue;
            }
            let ft = match ent.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            let md = if ft.is_symlink() {
                if !self.opts.follow_symlinks {
                    continue; // never follow, never treat a link as a duplicate of its target
                }
                match fs::metadata(&path) {
                    Ok(m) => m,
                    Err(_) => continue,
                }
            } else {
                match ent.metadata() {
                    Ok(m) => m,
                    Err(e) => {
                        self.errors.lock().unwrap().push((path, e.to_string()));
                        continue;
                    }
                }
            };
            if md.is_dir() {
                if self.opts.stay_on_filesystem && md.dev() != dev {
                    continue;
                }
                if self.opts.follow_symlinks && !self.visited_dirs.lock().unwrap().insert((md.dev(), md.ino())) {
                    continue; // symlink loop
                }
                subdirs.push(path);
            } else if md.is_file() {
                self.visit_file(&path, root, &md);
                let n = self.seen.load(Ordering::Relaxed);
                if n.is_multiple_of(2048) {
                    on_progress(n, self.bytes.load(Ordering::Relaxed));
                }
            }
        }
        subdirs.par_iter().for_each(|d| self.walk_dir(d, root, dev, skip, on_progress));
    }

    fn visit_file(&self, path: &Path, root: usize, md: &fs::Metadata) {
        self.seen.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(md.len(), Ordering::Relaxed);
        let size = md.len();
        if size < self.opts.min_size.max(1) {
            return;
        }
        if let Some(max) = self.opts.max_size {
            if size > max {
                return;
            }
        }
        // Online-only cloud files (Nextcloud/ownCloud virtual files, OneDrive/Dropbox placeholders):
        // no data on disk, and opening them would start a download.
        let lname = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if md.blocks() == 0 && size > 4096 || lname.ends_with(".nextcloud") || lname.ends_with(".owncloud") || lname.ends_with(".icloud") {
            self.placeholders.fetch_add(1, Ordering::Relaxed);
            return;
        }
        crate::engine::pause_point(self.cancel);
        // Opening a file costs far more than listing it on network shares and spinning disks,
        // so the head is read only when the extension gives no type and the type matters here.
        let ext = category::ext_lower(path);
        let mut category = category::by_extension(&ext);
        if category == Category::Other && self.sniff_unknown {
            let mut head = [0u8; category::HEAD_LEN];
            let n = crate::exact::open_for_samples(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
            category = category::by_magic(&head[..n], &ext).unwrap_or(category);
        }
        if !self.opts.categories.is_empty() && !self.opts.categories.contains(&category) {
            return;
        }
        let entry = FileEntry {
            path: path.to_path_buf(),
            size,
            dev: md.dev(),
            ino: md.ino(),
            nlink: md.nlink(),
            mtime_ns: md.mtime() * 1_000_000_000 + md.mtime_nsec(),
            ctime_ns: md.ctime() * 1_000_000_000 + md.ctime_nsec(),
            mode: md.permissions().mode(),
            category,
            reference: self.opts.roots[root].reference,
            root,
            media: Default::default(),
            remote_hashes: vec![],
        };
        self.out.lock().unwrap().push(entry);
    }
}
