//! Cloud drives (Google Drive, OneDrive, Dropbox, Box, pCloud, MEGA…) through rclone.
//!
//! Nothing is downloaded: the scan lists every file with the checksums the provider already
//! stores (`rclone lsjson -R --hash`) and groups files whose size and checksum agree. Clean-up
//! is a server-side move into `dupes-found/<batch>/` inside the scanned folder, journalled like
//! a local move, so it can be undone from History. Before each move the file and its keeper are
//! listed again: if either changed or vanished, the file is left alone.
//!
//! A cloud path is written the rclone way, `remote:folder/sub` (the remote name is whatever the
//! user called the drive in `rclone config`).
use crate::exec::{ExecReport, Journal, UndoReport};
use crate::model::*;
use crate::plan::{Action, Plan, PlanOp};
use crate::rules::Selection;
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Batch action key in the journal.
pub const ACTION_KEY: &str = "cloud-move";

/// Providers offered by "Connect a cloud drive": rclone backend type and display name.
/// Each signs in through the provider's own web page (rclone opens the browser).
pub const PROVIDERS: &[(&str, &str)] =
    &[("drive", "Google Drive"), ("onedrive", "Microsoft OneDrive"), ("dropbox", "Dropbox"), ("box", "Box"), ("pcloud", "pCloud"), ("mega", "MEGA")];

/// Checksum types in order of preference when two files share several.
const HASH_ORDER: &[&str] = &["sha256", "sha1", "md5", "quickxor", "dropbox", "whirlpool", "crc32"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    /// rclone backend type ("drive", "onedrive", "local", …).
    pub kind: String,
}

impl Remote {
    pub fn label(&self) -> String {
        match PROVIDERS.iter().find(|(k, _)| *k == self.kind) {
            Some((_, l)) => format!("{} ({})", self.name, l),
            None => format!("{} ({})", self.name, self.kind),
        }
    }
}

pub fn available() -> bool {
    crate::similar::tools::rclone().is_some()
}

fn rclone() -> Result<Command, String> {
    let p = crate::similar::tools::rclone().ok_or("rclone is not installed. Install it (sudo apt install rclone, or from rclone.org) to use cloud drives.")?;
    let mut c = Command::new(p);
    c.stdin(Stdio::null());
    Ok(c)
}

/// Whether this backend type can be listed for the given name (MEGA is missing from some
/// distribution builds of rclone).
pub fn supports(kind: &str) -> bool {
    let Ok(mut c) = rclone() else { return false };
    c.args(["help", "backend", kind]).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

/// The drives configured in rclone.
pub fn remotes() -> Result<Vec<Remote>, String> {
    let out = rclone()?.args(["listremotes", "--long"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(last_line(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (name, kind) = l.split_once(':')?;
            let name = name.trim();
            (!name.is_empty()).then(|| Remote { name: name.to_string(), kind: kind.trim().to_string() })
        })
        .collect())
}

/// Sign in to a new drive: `rclone config create NAME TYPE`, which opens the provider's sign-in
/// page in the browser and waits for it. Blocks until done.
pub fn connect(name: &str, kind: &str) -> Result<(), String> {
    if !valid_name(name) {
        return Err("Use letters, digits, spaces, dots, dashes or underscores for the name.".into());
    }
    let out = rclone()?.args(["config", "create", name, kind]).stdout(Stdio::piped()).stderr(Stdio::piped()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(last_line(&out.stderr))
    }
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && !n.starts_with(' ') && !n.starts_with('-') && n.chars().all(|c| c.is_alphanumeric() || " _-.+@".contains(c))
}

/// `remote:path` (not an absolute or relative local path).
pub fn is_cloud_path(p: &Path) -> bool {
    let Some(s) = p.to_str() else { return false };
    if s.starts_with('/') || s.starts_with('.') || s.starts_with('~') {
        return false;
    }
    match s.split_once(':') {
        Some((name, _)) => valid_name(name),
        None => false,
    }
}

fn remote_name(p: &str) -> &str {
    p.split_once(':').map(|(n, _)| n).unwrap_or("")
}

/// Join a cloud folder and a relative path.
pub fn join(root: &str, rel: &str) -> String {
    if rel.is_empty() {
        root.to_string()
    } else if root.ends_with(':') || root.ends_with('/') {
        format!("{}{}", root, rel)
    } else {
        format!("{}/{}", root, rel)
    }
}

pub fn is_cloud_result(r: &ScanResult) -> bool {
    !r.options_roots.is_empty() && r.options_roots.iter().all(|x| is_cloud_path(&x.path))
}

fn last_line(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(b);
    let l = s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("rclone failed").trim();
    // rclone prefixes "2026/11/26 10:00:00 ERROR : ": keep the message.
    match l.find(" : ") {
        Some(i) if l.contains("ERROR") || l.contains("NOTICE") || l.contains("Failed") => l[i + 3..].to_string(),
        _ => l.to_string(),
    }
}

/// Extra flags for one remote type. Local disks have no stored checksums, so one is computed
/// (only md5, to read each file once); cloud drives return the ones they keep.
fn hash_flags(kind: &str) -> Vec<&'static str> {
    if kind == "local" {
        vec!["--hash-type", "md5"]
    } else {
        vec![]
    }
}

#[derive(Debug, Clone, Default)]
struct Entry {
    path: String,
    size: i64,
    mtime_ns: i64,
    hashes: Vec<String>,
}

fn parse_entry(v: &serde_json::Value) -> Option<Entry> {
    if v.get("IsDir").and_then(|x| x.as_bool()).unwrap_or(false) {
        return None;
    }
    let mut hashes = Vec::new();
    if let Some(h) = v.get("Hashes").and_then(|h| h.as_object()) {
        for (k, val) in h {
            if let Some(s) = val.as_str() {
                if !s.is_empty() {
                    hashes.push(format!("{}:{}", k, s.to_ascii_lowercase()));
                }
            }
        }
    }
    hashes.sort_by_key(|h| HASH_ORDER.iter().position(|o| h.starts_with(&format!("{}:", o))).unwrap_or(99));
    Some(Entry {
        path: v.get("Path").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        size: v.get("Size").and_then(|x| x.as_i64()).unwrap_or(-1),
        mtime_ns: v.get("ModTime").and_then(|x| x.as_str()).and_then(parse_time).unwrap_or(0),
        hashes,
    })
}

/// RFC 3339 ("2026-11-26T10:00:00.123+01:00" or "…Z") to Unix nanoseconds.
pub fn parse_time(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    let mut i = 19;
    let mut frac = 0i64;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let digits = &s[start..i];
        let mut f = digits.chars().take(9).collect::<String>();
        while f.len() < 9 {
            f.push('0');
        }
        frac = f.parse().unwrap_or(0);
    }
    let offset = match b.get(i) {
        Some(b'+') | Some(b'-') => {
            let sign = if b[i] == b'-' { -1 } else { 1 };
            sign * (num(i + 1..i + 3)? * 3600 + num(i + 4..i + 6)? * 60)
        }
        _ => 0,
    };
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + h * 3600 + mi * 60 + se - offset) * 1_000_000_000 + frac)
}

fn is_missing(err: &str) -> bool {
    err.contains("not found") || err.contains("doesn't exist") || err.contains("no such file")
}

/// Re-lists files just before they are touched. Each folder is listed once (one request for all
/// its files instead of one per file), the first time a file in it is asked about.
struct Lister {
    kinds: HashMap<String, String>,
    dirs: HashMap<String, Result<HashMap<String, Entry>, String>>,
}

impl Lister {
    fn new() -> Lister {
        Lister { kinds: remotes().unwrap_or_default().into_iter().map(|r| (r.name, r.kind)).collect(), dirs: HashMap::new() }
    }

    fn split(path: &str) -> (String, String) {
        match path.rsplit_once('/') {
            // "t:/b.jpg" lives in "t:/" (the root), not "t:" (rclone's default folder).
            Some((d, n)) if d.ends_with(':') => (format!("{}/", d), n.to_string()),
            Some((d, n)) if d.contains(':') => (d.to_string(), n.to_string()),
            _ => match path.split_once(':') {
                Some((r, n)) => (format!("{}:", r), n.to_string()),
                None => (String::new(), path.to_string()),
            },
        }
    }

    fn list(&self, dir: &str) -> Result<HashMap<String, Entry>, String> {
        let kind = self.kinds.get(remote_name(dir)).map(String::as_str).unwrap_or("");
        let out = rclone()?
            .args(["lsjson", "--hash", "--files-only", "--no-mimetype"])
            .args(hash_flags(kind))
            .arg(if dir.ends_with(':') || dir.ends_with('/') { dir.to_string() } else { format!("{}/", dir) })
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            if is_missing(&String::from_utf8_lossy(&out.stderr)) {
                return Ok(HashMap::new());
            }
            return Err(last_line(&out.stderr));
        }
        let v: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        Ok(v.iter().filter_map(parse_entry).map(|e| (e.path.clone(), e)).collect())
    }

    /// The file as it is now: None if it is gone.
    fn stat(&mut self, path: &str) -> Result<Option<Entry>, String> {
        let (dir, name) = Lister::split(path);
        if !self.dirs.contains_key(&dir) {
            let l = self.list(&dir);
            self.dirs.insert(dir.clone(), l);
        }
        match &self.dirs[&dir] {
            Ok(m) => Ok(m.get(&name).cloned()),
            Err(e) => Err(e.clone()),
        }
    }
}

fn run(args: &[&str]) -> Result<(), String> {
    let out = rclone()?.args(args).stdout(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(last_line(&out.stderr))
    }
}

/// Server-side move of one file (rclone falls back to copy + delete where a provider has no move).
fn moveto(src: &str, dst: &str) -> Result<(), String> {
    run(&["moveto", src, dst])
}

fn share_hash(a: &[String], b: &[String]) -> bool {
    a.iter().any(|h| b.contains(h))
}

/// Scan cloud folders. Every root must be a cloud path; mixing with local folders is refused
/// because local files have no provider checksums to compare with.
pub fn scan(opts: &ScanOptions, cancel: &AtomicBool, progress: &(dyn Fn(Progress) + Sync)) -> ScanResult {
    let t0 = std::time::Instant::now();
    let mut result = ScanResult { options_roots: opts.roots.clone(), ..Default::default() };
    if let Some(local) = opts.roots.iter().find(|r| !is_cloud_path(&r.path)) {
        result.errors.push((local.path.clone(), "Cloud drives and folders on this computer can't be scanned together. Scan them separately.".into()));
        return result;
    }
    let kinds = match remotes() {
        Ok(k) => k.into_iter().map(|r| (r.name, r.kind)).collect::<HashMap<_, _>>(),
        Err(e) => {
            result.errors.push((PathBuf::from("rclone"), e));
            return result;
        }
    };
    let excludes = crate::scan::build_globset(&opts.excludes);
    let mut files: Vec<FileEntry> = Vec::new();
    let (mut no_hash, mut native_docs) = (0u64, 0u64);
    let mut no_hash_remotes: HashSet<String> = HashSet::new();
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    for (ri, root) in opts.roots.iter().enumerate() {
        let root_s = root.path.to_string_lossy().into_owned();
        let name = remote_name(&root_s).to_string();
        let Some(kind) = kinds.get(&name) else {
            result.errors.push((root.path.clone(), format!("There is no cloud drive called \"{}\". Connect it first.", name)));
            continue;
        };
        let dev = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            name.hash(&mut h);
            h.finish() | (1 << 63)
        };
        let mut cmd = match rclone() {
            Ok(c) => c,
            Err(e) => {
                result.errors.push((root.path.clone(), e));
                return result;
            }
        };
        cmd.args(["lsjson", "-R", "--hash", "--files-only", "--no-mimetype", "--fast-list"]).args(hash_flags(kind)).arg(&root_s);
        let mut child = match cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => {
                result.errors.push((root.path.clone(), e.to_string()));
                continue;
            }
        };
        let mut stderr = child.stderr.take().unwrap();
        let err_thread = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = stderr.read_to_end(&mut s);
            s
        });
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut cancelled = false;
        for line in reader.lines() {
            crate::engine::pause_point(cancel);
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                cancelled = true;
                break;
            }
            let Ok(line) = line else { break };
            let t = line.trim().trim_start_matches('[').trim_end_matches(']').trim().trim_end_matches(',');
            if t.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(t) else { continue };
            let Some(e) = parse_entry(&v) else { continue };
            result.stats.files_seen += 1;
            if result.stats.files_seen.is_multiple_of(200) {
                progress(Progress { stage: Stage::Walking, done: 0, total: 0, bytes: 0, files_seen: result.stats.files_seen });
            }
            if e.size < 0 {
                // Google Docs, Sheets and Slides have no size or checksum of their own.
                native_docs += 1;
                continue;
            }
            let size = e.size as u64;
            result.stats.bytes_seen += size;
            if e.path.split('/').any(|c| c == "dupes-found" || (!opts.include_hidden && c.starts_with('.'))) {
                continue;
            }
            if size < opts.min_size || opts.max_size.is_some_and(|m| size > m) || size == 0 {
                continue;
            }
            let full = join(&root_s, &e.path);
            let fp = PathBuf::from(&full);
            if fp.ancestors().any(|a| excludes.is_match(a)) {
                continue;
            }
            let category = crate::category::by_extension(&crate::category::ext_lower(&fp));
            if !opts.categories.is_empty() && !opts.categories.contains(&category) {
                continue;
            }
            // Nested roots list a file twice: keep one entry, protected if either root is.
            if let Some(&i) = seen.get(&fp) {
                let f: &mut FileEntry = &mut files[i];
                if root.reference && !f.reference {
                    f.reference = true;
                    f.root = ri;
                }
                continue;
            }
            if e.hashes.is_empty() {
                no_hash += 1;
                no_hash_remotes.insert(name.clone());
                continue;
            }
            seen.insert(fp.clone(), files.len());
            files.push(FileEntry {
                path: fp,
                size,
                dev,
                ino: files.len() as u64 + 1,
                nlink: 1,
                mtime_ns: e.mtime_ns,
                ctime_ns: e.mtime_ns,
                mode: 0o100644,
                category,
                reference: root.reference,
                root: ri,
                media: Default::default(),
                remote_hashes: e.hashes,
            });
        }
        let status = child.wait();
        let err = err_thread.join().unwrap_or_default();
        if cancelled {
            break;
        }
        if !status.map(|s| s.success()).unwrap_or(false) {
            result.errors.push((root.path.clone(), last_line(&err)));
        }
    }
    progress(Progress { stage: Stage::Grouping, done: 0, total: 1, bytes: 0, files_seen: result.stats.files_seen });

    // Union files that share size and any checksum (two drives may only share some types).
    let mut parent: Vec<usize> = (0..files.len()).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    let mut first: HashMap<(u64, &str), usize> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        for h in &f.remote_hashes {
            match first.get(&(f.size, h.as_str())) {
                Some(&j) => {
                    let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                    if a != b {
                        parent[a] = b;
                    }
                }
                None => {
                    first.insert((f.size, h.as_str()), i);
                }
            }
        }
    }
    let mut sets: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..files.len() {
        let r = find(&mut parent, i);
        sets.entry(r).or_default().push(i);
    }
    let mut exact: Vec<Vec<usize>> = sets.into_values().filter(|s| s.len() > 1).collect();
    exact.iter_mut().for_each(|s| s.sort());
    exact.sort();
    let mut groups: Vec<Group> = exact
        .iter()
        .filter(|g| g.iter().any(|&m| !files[m].reference))
        .map(|g| Group {
            id: 0,
            kind: MatchKind::Exact,
            score: 100,
            category: files[g[0]].category,
            members: g.clone(),
            exact_sets: vec![1; g.len()],
            detector: "content".into(),
        })
        .collect();
    groups.sort_by_key(|g| {
        let total: u64 = g.members.iter().map(|&m| files[m].size).sum();
        let max = g.members.iter().map(|&m| files[m].size).max().unwrap_or(0);
        std::cmp::Reverse(total - max)
    });
    for (i, g) in groups.iter_mut().enumerate() {
        g.id = i;
    }
    result.stats.candidates_after_size = files.len() as u64;
    result.folders = crate::engine::find_duplicate_folders(&files, &exact, &opts.roots, &[]);
    let mut used: Vec<&str> = files.iter().filter_map(|f| f.remote_hashes.first()).filter_map(|h| h.split(':').next()).collect();
    used.sort();
    used.dedup();
    if !used.is_empty() {
        result.notes.push(format!("Compared by the checksums your cloud drive already keeps ({}). Nothing was downloaded.", used.join(", ")));
    }
    if native_docs > 0 {
        result.notes.push(format!("{} Google Docs, Sheets or Slides were skipped: they have no checksum to compare.", native_docs));
    }
    if no_hash > 0 {
        let mut r: Vec<String> = no_hash_remotes.into_iter().collect();
        r.sort();
        result.notes.push(format!("{} files on {} were skipped: this drive gives no checksums (encrypted remotes, for example).", no_hash, r.join(", ")));
    }
    let m = &opts.modes;
    if m.photos || m.music || m.videos || m.documents || m.names {
        result.notes.push("Cloud scans find exact copies only. Similar photos, music, videos and documents need the files on this computer.".into());
    }
    result.files = files;
    result.groups = groups;
    result.stats.elapsed_ms = t0.elapsed().as_millis() as u64;
    if cancel.load(Ordering::Relaxed) {
        result.notes.push("Scan was cancelled; results are partial.".into());
    }
    progress(Progress { stage: Stage::Done, done: 1, total: 1, bytes: 0, files_seen: result.stats.files_seen });
    result
}

/// Where a file of `root` goes: `<root>/dupes-found/<batch>/<path inside root>`.
fn destination(root: &str, batch: &str, file: &str) -> String {
    let rel = file.strip_prefix(root).unwrap_or(file).trim_start_matches('/');
    join(&join(root, &format!("dupes-found/{}", batch)), rel)
}

/// The cloud plan: exact copies only, moved within their own drive. Same invariants as local
/// plans: every group keeps a copy, the keeper is never marked, protected folders are untouched.
pub fn build_plan(r: &ScanResult, sel: &Selection, action: &Action) -> Result<Plan, String> {
    if !matches!(action, Action::MoveTo(_)) {
        return Err(
            "On cloud drives, duplicates are moved to a dupes-found folder on the same drive, so they can be put back. Choose \"Move to dupes-found\".".into(),
        );
    }
    let batch = crate::plan::batch_name();
    let mut ops = Vec::new();
    let mut dest_roots: Vec<PathBuf> = Vec::new();
    for (gi, g) in r.groups.iter().enumerate() {
        let marked: Vec<usize> = g.members.iter().copied().filter(|&m| sel.marked[m]).collect();
        if marked.is_empty() {
            continue;
        }
        if marked.len() == g.members.len() {
            return Err(format!("Group {} would lose every copy ({}); unmark at least one file.", gi + 1, r.files[g.members[0]].path.display()));
        }
        let keeper = sel.keeper[gi];
        if sel.marked[keeper] {
            return Err(format!("The keeper of group {} is marked: {}", gi + 1, r.files[keeper].path.display()));
        }
        if g.kind != MatchKind::Exact {
            return Err("Only exact copies can be cleaned up on cloud drives.".into());
        }
        let kf = &r.files[keeper];
        for m in marked {
            let f = &r.files[m];
            if f.reference {
                return Err(format!("{} is in a protected folder and cannot be changed.", f.path.display()));
            }
            let root = r.options_roots[f.root].path.to_string_lossy().into_owned();
            let dst = destination(&root, &batch, &f.path.to_string_lossy());
            let droot = PathBuf::from(join(&root, &format!("dupes-found/{}", batch)));
            if !dest_roots.contains(&droot) {
                dest_roots.push(droot);
            }
            ops.push(PlanOp {
                file: m,
                group: gi,
                src: f.path.clone(),
                keeper: kf.path.clone(),
                exact: true,
                size: f.size,
                mtime_ns: f.mtime_ns,
                ino: f.ino,
                mode: f.mode,
                dst: Some(PathBuf::from(dst)),
                remote_hashes: f.remote_hashes.clone(),
            });
        }
    }
    let mut warnings = Vec::new();
    if !ops.is_empty() {
        warnings.push(
            "Files stay on your cloud drive, in a dupes-found folder, until you empty it from History. They still count towards your storage until then."
                .into(),
        );
    }
    let bytes = ops.iter().map(|o| o.size).sum();
    Ok(Plan { action: action.clone(), batch, ops, bytes, warnings, dest_roots })
}

pub fn is_cloud_plan(plan: &Plan) -> bool {
    plan.ops.first().is_some_and(|o| is_cloud_path(&o.src))
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Re-check the file and its keeper, then move it server-side. Journalled before and after.
pub fn execute(plan: &Plan, journal: &mut Journal, cancel: &AtomicBool, progress: &dyn Fn(usize, usize)) -> anyhow::Result<ExecReport> {
    let dest = plan.dest_roots.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n");
    journal.conn.execute("INSERT INTO batch(created, action, dest, state, bytes) VALUES(?1, ?2, ?3, 'running', 0)", params![now(), ACTION_KEY, dest])?;
    let batch_id = journal.conn.last_insert_rowid();
    let mut rep = ExecReport { batch_id, reached: plan.ops.len(), ..Default::default() };
    let mut lister = Lister::new();
    let mut manifest: HashMap<PathBuf, String> = HashMap::new();
    for (seq, op) in plan.ops.iter().enumerate() {
        progress(seq, plan.ops.len());
        if cancel.load(Ordering::Relaxed) {
            rep.cancelled = true;
            rep.reached = seq;
            break;
        }
        let src = op.src.to_string_lossy().into_owned();
        let dst = op.dst.as_ref().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let now_src = match lister.stat(&src) {
            Ok(Some(e)) => e,
            Ok(None) => {
                rep.skipped.push((op.src.clone(), "it is no longer there".into()));
                continue;
            }
            Err(e) => {
                rep.failed.push((op.src.clone(), e));
                continue;
            }
        };
        if now_src.size != op.size as i64 || !share_hash(&now_src.hashes, &op.remote_hashes) {
            rep.skipped.push((op.src.clone(), "it changed since the scan".into()));
            continue;
        }
        let keeper = lister.stat(&op.keeper.to_string_lossy()).ok().flatten();
        match keeper {
            Some(k) if k.size == now_src.size && share_hash(&k.hashes, &now_src.hashes) => {}
            _ => {
                rep.skipped.push((op.src.clone(), "the copy being kept changed or is gone".into()));
                continue;
            }
        }
        if !matches!(lister.stat(&dst), Ok(None)) {
            rep.skipped.push((op.src.clone(), "something already exists where it would be moved".into()));
            continue;
        }
        journal.conn.execute(
            "INSERT INTO op(batch, seq, src, dst, keeper, size, mtime, mode, state, exact) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'pending',1)",
            params![batch_id, seq as i64, src, dst, op.keeper.to_string_lossy(), op.size as i64, op.mtime_ns, op.mode],
        )?;
        match moveto(&src, &dst) {
            Ok(()) => {
                journal.conn.execute("UPDATE op SET state='done' WHERE batch=?1 AND seq=?2", params![batch_id, seq as i64])?;
                rep.done += 1;
                rep.bytes += op.size;
                if let Some(root) = plan.dest_roots.iter().find(|r| dst.starts_with(&*r.to_string_lossy())) {
                    let line = serde_json::json!({
                        "original": src, "moved_to": dst, "keeper": op.keeper, "size": op.size,
                        "mtime_ns": op.mtime_ns, "checksums": now_src.hashes,
                    });
                    let m = manifest.entry(root.clone()).or_default();
                    m.push_str(&line.to_string());
                    m.push('\n');
                }
            }
            Err(e) => {
                journal.conn.execute("UPDATE op SET state='failed', error=?3 WHERE batch=?1 AND seq=?2", params![batch_id, seq as i64, e])?;
                rep.failed.push((op.src.clone(), e));
            }
        }
    }
    progress(plan.ops.len(), plan.ops.len());
    // A MANIFEST.jsonl in each batch folder, so the files can be put back by hand too.
    for (root, text) in manifest {
        let target = join(&root.to_string_lossy(), "MANIFEST.jsonl");
        if let Ok(mut c) = rclone() {
            if let Ok(mut child) = c.args(["rcat", &target]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                if let Some(mut si) = child.stdin.take() {
                    let _ = si.write_all(text.as_bytes());
                }
                let _ = child.wait();
            }
        }
    }
    let state = if rep.cancelled || !rep.failed.is_empty() { "partial" } else { "done" };
    journal.conn.execute("UPDATE batch SET state=?2, bytes=?3 WHERE id=?1", params![batch_id, state, rep.bytes as i64])?;
    Ok(rep)
}

fn batch_roots(journal: &Journal, batch: i64) -> Vec<String> {
    let dest: Option<String> = journal.conn.query_row("SELECT dest FROM batch WHERE id=?1", params![batch], |r| r.get(0)).ok().flatten();
    dest.unwrap_or_default().lines().filter(|l| !l.is_empty()).map(String::from).collect()
}

/// Remove a batch folder's manifest and its now-empty folders (never a file of the user's).
fn tidy_batch_folder(root: &str) {
    let _ = run(&["deletefile", &join(root, "MANIFEST.jsonl")]);
    let _ = run(&["rmdirs", root]);
    // And dupes-found itself once nothing else is in it (rmdir refuses a non-empty folder).
    if let Some((parent, _)) = root.rsplit_once('/') {
        if parent.ends_with("dupes-found") {
            let _ = run(&["rmdir", parent]);
        }
    }
}

/// Move a cloud batch's files back where they were.
pub fn undo(journal: &mut Journal, batch_id: i64) -> anyhow::Result<UndoReport> {
    let mut lister = Lister::new();
    let ops: Vec<(i64, String, String, String)> = {
        let mut st = journal.conn.prepare("SELECT seq, src, dst, state FROM op WHERE batch=?1 AND state IN ('done','pending') ORDER BY seq DESC")?;
        let rows = st.query_map(params![batch_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.flatten().collect()
    };
    let mut rep = UndoReport::default();
    for (seq, src, dst, state) in ops {
        let src_now = lister.stat(&src);
        let dst_now = lister.stat(&dst);
        let res: Result<(), String> = match (src_now, dst_now) {
            (Err(e), _) | (_, Err(e)) => Err(e),
            (Ok(Some(_)), _) => Err("a file already exists at the original location".into()),
            (Ok(None), Ok(None)) => Err("no longer in dupes-found".into()),
            (Ok(None), Ok(Some(_))) => moveto(&dst, &src),
        };
        if state == "pending" {
            // Interrupted mid-move: put it back if it got there, and never report it either way.
            journal.conn.execute("UPDATE op SET state='undone' WHERE batch=?1 AND seq=?2", params![batch_id, seq])?;
            continue;
        }
        match res {
            Ok(()) => {
                journal.conn.execute("UPDATE op SET state='undone' WHERE batch=?1 AND seq=?2", params![batch_id, seq])?;
                rep.restored += 1;
            }
            Err(e) => rep.skipped.push((PathBuf::from(src), e)),
        }
    }
    let state = if rep.skipped.is_empty() { "undone" } else { "partially undone" };
    journal.conn.execute("UPDATE batch SET state=?2 WHERE id=?1", params![batch_id, state])?;
    if rep.skipped.is_empty() {
        for root in batch_roots(journal, batch_id) {
            tidy_batch_folder(&root);
        }
    }
    Ok(rep)
}

/// Delete a cloud batch's files from dupes-found, each only while its keeper still exists with
/// the same checksum. Providers with a trash (Google Drive, OneDrive, Dropbox, Box) keep them
/// there for a while.
pub fn empty_batch(journal: &mut Journal, batch: i64) -> anyhow::Result<(usize, u64, Vec<(PathBuf, String)>)> {
    let mut lister = Lister::new();
    let ops: Vec<(i64, String, String, u64)> = {
        let mut st = journal.conn.prepare("SELECT seq, dst, keeper, size FROM op WHERE batch=?1 AND state='done' AND dst IS NOT NULL")?;
        let rows = st.query_map(params![batch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? as u64)))?;
        rows.flatten().collect()
    };
    let (mut deleted, mut freed, mut kept) = (0usize, 0u64, Vec::new());
    for (seq, dst, keeper, size) in ops {
        let Ok(Some(d)) = lister.stat(&dst) else { continue };
        let safe = matches!(lister.stat(&keeper), Ok(Some(k)) if k.size == d.size && share_hash(&k.hashes, &d.hashes));
        if !safe {
            kept.push((PathBuf::from(dst), "the copy that was kept has changed or is gone, so this one was not deleted".into()));
            continue;
        }
        match run(&["deletefile", &dst]) {
            Ok(()) => {
                journal.conn.execute("UPDATE op SET state='emptied' WHERE batch=?1 AND seq=?2", params![batch, seq])?;
                deleted += 1;
                freed += size;
            }
            Err(e) => kept.push((PathBuf::from(dst), e)),
        }
    }
    if kept.is_empty() {
        for root in batch_roots(journal, batch) {
            tidy_batch_folder(&root);
        }
    }
    let state = if kept.is_empty() { "emptied" } else { "partially emptied" };
    journal.conn.execute("UPDATE batch SET state=?2 WHERE id=?1", params![batch, state])?;
    Ok((deleted, freed, kept))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert!(is_cloud_path(Path::new("gdrive:")));
        assert!(is_cloud_path(Path::new("my drive:Photos/2024")));
        assert!(!is_cloud_path(Path::new("/home/a:b")));
        assert!(!is_cloud_path(Path::new("./x:y")));
        assert!(!is_cloud_path(Path::new("photos")));
        assert_eq!(join("gdrive:", "a/b"), "gdrive:a/b");
        assert_eq!(join("gdrive:Photos", "a"), "gdrive:Photos/a");
        assert_eq!(destination("gdrive:Photos", "B", "gdrive:Photos/x/y.jpg"), "gdrive:Photos/dupes-found/B/x/y.jpg");
        assert_eq!(destination("gdrive:", "B", "gdrive:y.jpg"), "gdrive:dupes-found/B/y.jpg");
    }

    #[test]
    fn split() {
        assert_eq!(Lister::split("gdrive:a/b.jpg"), ("gdrive:a".into(), "b.jpg".into()));
        assert_eq!(Lister::split("gdrive:b.jpg"), ("gdrive:".into(), "b.jpg".into()));
        assert_eq!(Lister::split("t:/tmp/x/b.jpg"), ("t:/tmp/x".into(), "b.jpg".into()));
        assert_eq!(Lister::split("t:/b.jpg"), ("t:/".into(), "b.jpg".into()));
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-11-26T10:00:00.5+01:00"), Some((1_795_687_200 - 3600) * 1_000_000_000 + 500_000_000));
    }
}
