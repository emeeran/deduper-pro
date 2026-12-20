//! Orchestrates a full scan: walk, exact pipeline, per-media similarity, grouping.
use crate::cache::{Cache, Kind};
use crate::exact;
use crate::model::*;
use crate::scan::Walker;
use crate::similar::{audio, docs, photo, video};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static PAUSED: AtomicBool = AtomicBool::new(false);
/// Set while the system is short of memory (see `watch_memory`).
static THROTTLED: AtomicBool = AtomicBool::new(false);

/// Pause or resume the running scan (workers wait at their next file).
pub fn set_paused(p: bool) {
    PAUSED.store(p, Ordering::Relaxed);
}
pub fn is_paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}
/// Whether the running scan has slowed to one worker because the system is short of memory.
pub fn is_throttled() -> bool {
    THROTTLED.load(Ordering::Relaxed)
}

/// Longest a worker waits out memory pressure before it goes on anyway.
const THROTTLE_WAIT: Duration = Duration::from_secs(60);

/// Called by workers between files: blocks while paused, returns early on cancel. While the
/// system is short of memory only the pool's first worker goes on, so the scan keeps moving with
/// one file in flight instead of stopping (its own memory may be what is short).
pub fn pause_point(cancel: &AtomicBool) {
    let mut since = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if PAUSED.load(Ordering::Relaxed) {
            since = Instant::now();
        } else if !(THROTTLED.load(Ordering::Relaxed) && rayon::current_thread_index().is_some_and(|i| i > 0) && since.elapsed() < THROTTLE_WAIT) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Worker threads for network shares (see `scan`).
const NETWORK_THREADS: usize = 8;

/// Worker threads for a gentle scan: half the cores.
fn gentle_threads() -> usize {
    std::thread::available_parallelism().map(|n| (n.get() / 2).max(1)).unwrap_or(2)
}

pub fn scan(opts: &ScanOptions, cancel: &AtomicBool, progress: &(dyn Fn(Progress) + Sync)) -> ScanResult {
    PAUSED.store(false, Ordering::Relaxed);
    THROTTLED.store(false, Ordering::Relaxed);
    if opts.roots.iter().any(|r| crate::cloud::is_cloud_path(&r.path)) {
        return crate::cloud::scan(opts, cancel, progress);
    }
    // Spinning disks get slower with many parallel readers: use two, and read in on-disk order.
    // Network shares are the opposite: each request waits a round trip, so more in flight keep the
    // link busy (a 100 Mbit share, 10k files: 284 s with two, 226 s with eight). Those workers
    // mostly wait, and run on idle CPU time, so a gentle scan gives them eight too. SSDs use every
    // core, or half of them in a gentle scan.
    let kinds: Vec<crate::paths::DriveKind> = opts.roots.iter().map(|r| crate::paths::drive_kind(&r.path)).collect();
    let mut opts = opts.clone();
    if opts.threads.is_none() {
        if kinds.contains(&crate::paths::DriveKind::Hdd) {
            opts.threads = Some(2);
            opts.disk_order = true;
        } else if kinds.contains(&crate::paths::DriveKind::Network) {
            opts.threads = Some(NETWORK_THREADS);
        } else if opts.gentle {
            opts.threads = Some(gentle_threads());
        }
    }
    let opts = &opts;
    let low = opts.low_priority;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(opts.threads.unwrap_or(0))
        .start_handler(move |_| {
            if low {
                lower_priority();
            }
        })
        .build();
    // Dropping `finished` at the end of the scan wakes the watcher at once.
    let (finished, watch_until) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|sc| {
        // Started before this thread lowers its priority, so it keeps watching on a busy system.
        sc.spawn(move || watch_memory(watch_until));
        if low {
            lower_priority();
        }
        let r = match pool {
            Ok(p) => p.install(|| scan_inner(opts, cancel, progress)),
            Err(_) => scan_inner(opts, cancel, progress),
        };
        drop(finished);
        r
    })
}

/// Idle CPU scheduling (the thread runs only on time nothing else wants), falling back to nice 10,
/// and the idle I/O class, for the calling thread. Tools it starts (ffmpeg, fpcalc, pdftotext)
/// inherit both. Linux; errors are ignored.
fn lower_priority() {
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 10);
        let param = libc::sched_param { sched_priority: 0 };
        libc::sched_setscheduler(0, libc::SCHED_IDLE, &param);
        // ioprio_set(IOPRIO_WHO_PROCESS, tid, IOPRIO_PRIO_VALUE(IOPRIO_CLASS_IDLE, 0))
        const IOPRIO_CLASS_IDLE: libc::c_long = 3;
        const IOPRIO_CLASS_SHIFT: libc::c_long = 13;
        libc::syscall(libc::SYS_ioprio_set, 1 as libc::c_long, tid as libc::c_long, IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT);
    }
}

/// Memory state from /proc: (available, total) in kB, and the share of the last 10 s in which
/// every task was stalled waiting for memory (PSI "full avg10", in percent; 0 without PSI).
fn memory_state() -> Option<(u64, u64, f32)> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| info.lines().find_map(|l| l.strip_prefix(name)?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok());
    let (avail, total) = (field("MemAvailable:")?, field("MemTotal:")?);
    let stall = std::fs::read_to_string("/proc/pressure/memory")
        .ok()
        .and_then(|p| p.lines().find(|l| l.starts_with("full"))?.split_whitespace().find_map(|w| w.strip_prefix("avg10=")?.parse().ok()))
        .unwrap_or(0.0);
    Some((avail, total, stall))
}

/// Whether to slow down: below 5% available memory or stalling, until back above 10% and calm.
fn memory_tight(was: bool, (avail, total, stall): (u64, u64, f32)) -> bool {
    if was {
        avail < total / 10 || stall > 2.0
    } else {
        avail < total / 20 || stall > 10.0
    }
}

/// Watches the system's memory once a second until the scan ends (`until` disconnects) and sets
/// `THROTTLED`.
fn watch_memory(until: std::sync::mpsc::Receiver<()>) {
    let mut tight = false;
    loop {
        if let Some(m) = memory_state() {
            tight = memory_tight(tight, m);
            THROTTLED.store(tight, Ordering::Relaxed);
        }
        if until.recv_timeout(Duration::from_secs(1)) != Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            break;
        }
    }
    THROTTLED.store(false, Ordering::Relaxed);
}

fn analyze<P: Send>(
    files: &mut [FileEntry],
    idxs: &[usize],
    cache: &Cache,
    kind: Kind,
    stage: Stage,
    cancel: &AtomicBool,
    progress: &(dyn Fn(Progress) + Sync),
    errors: &mut Vec<(std::path::PathBuf, String)>,
    from_bytes: impl Fn(&[u8]) -> Option<P> + Sync,
    to_bytes: impl Fn(&P) -> Vec<u8> + Sync,
    compute: impl Fn(&FileEntry) -> Result<(P, MediaInfo), String> + Sync,
) -> Vec<(usize, P)> {
    let done = AtomicU64::new(0);
    let total = idxs.len() as u64;
    let snapshot: &[FileEntry] = files;
    let results: Vec<(usize, Result<(P, Option<MediaInfo>), String>)> = idxs
        .par_iter()
        .map(|&i| {
            pause_point(cancel);
            if cancel.load(Ordering::Relaxed) {
                return (i, Err("cancelled".to_string()));
            }
            let f = &snapshot[i];
            let cached = cache.get(f, kind).and_then(|b| from_bytes(&b));
            let media_cached = cache.get(f, Kind::Media).and_then(|b| serde_json::from_slice::<MediaInfo>(&b).ok());
            let r = match (cached, media_cached) {
                (Some(p), Some(m)) => Ok((p, Some(m))),
                _ => compute(f).map(|(p, m)| {
                    cache.put(f, kind, to_bytes(&p));
                    cache.put(f, Kind::Media, serde_json::to_vec(&m).unwrap_or_default());
                    (p, Some(m))
                }),
            };
            let d = done.fetch_add(1, Ordering::Relaxed) + 1;
            progress(Progress { stage, done: d, total, bytes: 0, files_seen: snapshot.len() as u64 });
            (i, r)
        })
        .collect();
    let mut out = Vec::with_capacity(results.len());
    for (i, r) in results {
        match r {
            Ok((p, m)) => {
                if let Some(m) = m {
                    files[i].media = m.into();
                }
                out.push((i, p));
            }
            Err(e) if e == "cancelled" => {}
            Err(e) => errors.push((files[i].path.to_path_buf(), e)),
        }
    }
    out
}

fn scan_inner(opts: &ScanOptions, cancel: &AtomicBool, progress: &(dyn Fn(Progress) + Sync)) -> ScanResult {
    let t0 = Instant::now();
    let mut result = ScanResult { options_roots: opts.roots.clone(), ..Default::default() };

    // 1. Walk.
    progress(Progress { stage: Stage::Walking, done: 0, total: 0, bytes: 0, files_seen: 0 });
    let walker = Walker::new(opts, cancel);
    let placeholders = walker.placeholders_handle();
    let (mut files, walk_errors, outside) = walker.run(&|n, b| progress(Progress { stage: Stage::Walking, done: n, total: 0, bytes: b, files_seen: n }));
    result.errors.extend(walk_errors);
    let walker_placeholders = placeholders.load(Ordering::Relaxed);
    result.stats.files_seen = files.len() as u64;
    result.stats.bytes_seen = files.iter().map(|f| f.size).sum();

    let cache = match &opts.cache_path {
        Some(p) => Cache::open(p),
        None => Cache::disabled(),
    };
    // Only files the scan can look up: those sharing their size with another (exact matching) and
    // those the enabled similarity modes analyze. Most of a large tree is neither.
    let mut per_size: HashMap<u64, u32> = HashMap::new();
    for f in &files {
        *per_size.entry(f.size).or_default() += 1;
    }
    let m = &opts.modes;
    let analyzed = |c: Category| match c {
        Category::Photo => m.photos,
        Category::Music => m.music,
        Category::Video => m.videos,
        Category::Document | Category::Ebook => m.documents,
        Category::Other => false,
    };
    cache.preload(files.iter().filter(|f| per_size[&f.size] > 1 || analyzed(f.category)));
    drop(per_size);

    // 2. Exact pipeline (also used to annotate byte-identical members of similar groups).
    let ex = exact::find_exact(&files, &cache, cancel, &mut result.stats, progress, opts.disk_order);
    if walker_placeholders > 0 {
        result.notes.push(format!("{} online-only cloud files were skipped (not downloaded).", walker_placeholders));
    }
    result.errors.extend(ex.errors);
    result.already_linked = ex.linked;
    for &(i, c) in &ex.categories {
        files[i].category = c;
    }
    cache.flush();

    // Representatives per inode for media analysis; linked paths are re-attached afterwards.
    let mut inode_members: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        inode_members.entry(f.content_id(i)).or_default().push(i);
    }
    let reps_of = |cat: &[Category], files: &[FileEntry]| -> Vec<usize> {
        let mut seen = HashSet::new();
        (0..files.len()).filter(|&i| cat.contains(&files[i].category) && seen.insert(files[i].content_id(i))).collect()
    };

    let th = &opts.thresholds;
    let mut similar: Vec<(Vec<usize>, u8, Category, &'static str)> = Vec::new();
    let mut errs = Vec::new();
    let add_notes = |s: &str, notes: &mut Vec<String>| notes.push(s.to_string());

    if opts.modes.photos && !cancel.load(Ordering::Relaxed) {
        let idxs = reps_of(&[Category::Photo], &files);
        let items = analyze(
            &mut files,
            &idxs,
            &cache,
            Kind::Photo,
            Stage::Photos,
            cancel,
            progress,
            &mut errs,
            photo::PhotoPrint::from_bytes,
            |p| p.to_bytes(),
            |f| photo::fingerprint(&f.path.to_path_buf()),
        );
        result.stats.analyzed_media += items.len() as u64;
        // A RAW file and the JPEG the camera saved next to it are one shot, not duplicates.
        let mut stems: HashMap<(std::path::PathBuf, String), Vec<usize>> = HashMap::new();
        for &(i, _) in &items {
            let p = &files[i].path;
            if let (Some(d), Some(st)) = (p.parent(), p.file_stem()) {
                stems.entry((d.to_path_buf(), st.to_string_lossy().to_lowercase())).or_default().push(i);
            }
        }
        let mut pairs: HashSet<(usize, usize)> = HashSet::new();
        for v in stems.values().filter(|v| v.len() > 1) {
            for &a in v {
                for &b in v {
                    let ra = crate::category::is_raw(&crate::category::ext_lower(&files[a].path.to_path_buf()));
                    let rb = crate::category::is_raw(&crate::category::ext_lower(&files[b].path.to_path_buf()));
                    if ra != rb {
                        pairs.insert((a, b));
                    }
                }
            }
        }
        if crate::similar::tools::heif_convert().is_none() && items.len() < idxs.len() {
            add_notes("libheif (heif-dec) not found: HEIC/AVIF photos get exact matching only.", &mut result.notes);
        }
        for (c, s) in photo::cluster_with(&items, th, &|a, b| pairs.contains(&(a, b))) {
            similar.push((c, s, Category::Photo, "photo"));
        }
        cache.flush();
    }
    if opts.modes.music && !cancel.load(Ordering::Relaxed) {
        if crate::similar::tools::fpcalc().is_none() {
            add_notes("Chromaprint (fpcalc) not found: music is matched by tags and duration only.", &mut result.notes);
        }
        let idxs = reps_of(&[Category::Music], &files);
        let items = analyze(
            &mut files,
            &idxs,
            &cache,
            Kind::Audio,
            Stage::Music,
            cancel,
            progress,
            &mut errs,
            audio::AudioPrint::from_bytes,
            |p| p.to_bytes(),
            |f| audio::fingerprint(&f.path.to_path_buf()),
        );
        result.stats.analyzed_media += items.len() as u64;
        for (c, s) in audio::cluster(&items, th) {
            similar.push((c, s, Category::Music, "audio"));
        }
        cache.flush();
    }
    if opts.modes.videos && !cancel.load(Ordering::Relaxed) {
        if crate::similar::tools::ffmpeg().is_none() {
            add_notes("FFmpeg not found: similar-video detection was skipped.", &mut result.notes);
        } else {
            let idxs = reps_of(&[Category::Video], &files);
            let items = analyze(
                &mut files,
                &idxs,
                &cache,
                Kind::Video,
                Stage::Videos,
                cancel,
                progress,
                &mut errs,
                video::VideoPrint::from_bytes,
                |p| p.to_bytes(),
                |f| video::fingerprint(&f.path.to_path_buf()),
            );
            result.stats.analyzed_media += items.len() as u64;
            for (c, s) in video::cluster(&items, th) {
                similar.push((c, s, Category::Video, "video"));
            }
            cache.flush();
        }
    }
    if opts.modes.documents && !cancel.load(Ordering::Relaxed) {
        let idxs: Vec<usize> = reps_of(&[Category::Document, Category::Ebook], &files)
            .into_iter()
            .filter(|&i| {
                let e = crate::category::ext_lower(&files[i].path.to_path_buf());
                matches!(
                    e.as_str(),
                    "txt"
                        | "md"
                        | "markdown"
                        | "csv"
                        | "tex"
                        | "rtf"
                        | "html"
                        | "htm"
                        | "docx"
                        | "pptx"
                        | "odt"
                        | "odp"
                        | "ods"
                        | "epub"
                        | "pdf"
                        | "mobi"
                        | "azw"
                        | "azw3"
                        | "prc"
                        | "cbz"
                )
            })
            .collect();
        let items = analyze(
            &mut files,
            &idxs,
            &cache,
            Kind::Doc,
            Stage::Documents,
            cancel,
            progress,
            &mut errs,
            docs::DocPrint::from_bytes,
            |p| p.to_bytes(),
            |f| docs::fingerprint(&f.path.to_path_buf(), f.category),
        );
        result.stats.analyzed_media += items.len() as u64;
        for (c, s) in docs::cluster(&items, th) {
            let cat = files[c[0]].category;
            similar.push((c, s, cat, "text"));
        }
        cache.flush();
    }
    if opts.modes.names && !cancel.load(Ordering::Relaxed) {
        let mut by_name: HashMap<(Category, String), Vec<usize>> = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            let key = crate::rules::normalized_name(&f.path.to_path_buf());
            if key.chars().filter(|c| c.is_alphabetic()).count() >= 4 {
                by_name.entry((f.category, key)).or_default().push(i);
            }
        }
        // Which content groups (similar clusters and exact sets) each file is already in: a name
        // group adds nothing when one content group already holds all of its files.
        let mut owners: HashMap<usize, HashSet<usize>> = HashMap::new();
        for (ci, (c, ..)) in similar.iter().enumerate() {
            for &m in c {
                owners.entry(m).or_default().insert(ci);
            }
        }
        for (gi, g) in ex.groups.iter().enumerate() {
            for &m in g {
                owners.entry(m).or_default().insert(usize::MAX - gi);
            }
        }
        let covered = |v: &[usize]| {
            let mut it = v.iter().map(|m| owners.get(m).cloned().unwrap_or_default());
            let first = it.next().unwrap_or_default();
            !it.fold(first, |acc, s| acc.intersection(&s).copied().collect()).is_empty()
        };
        for v in by_name.into_values() {
            // Very common names ("image", "document") carry no signal.
            if v.len() >= 2 && v.len() <= 25 && !covered(&v) {
                let cat = files[v[0]].category;
                similar.push((v, 60, cat, "name"));
            }
        }
    }
    // "Could not analyze" entries are reported, never silently dropped.
    result.errors.extend(errs);

    // 3. Grouping.
    cache.flush();
    cache.maintain();
    progress(Progress { stage: Stage::Grouping, done: 0, total: 0, bytes: 0, files_seen: files.len() as u64 });
    let mut exact_of: HashMap<usize, usize> = HashMap::new();
    for (gi, g) in ex.groups.iter().enumerate() {
        for &m in g {
            exact_of.insert(m, gi);
        }
    }
    let mut absorbed = vec![false; ex.groups.len()];
    let mut groups: Vec<Group> = Vec::new();
    for (cluster, score, cat, det) in similar {
        // Re-attach hardlinked paths and the full exact set of every member.
        let mut members: Vec<usize> = Vec::new();
        let mut sets: HashSet<usize> = HashSet::new();
        for &i in &cluster {
            for &m in &inode_members[&files[i].content_id(i)] {
                members.push(m);
            }
            if let Some(&g) = exact_of.get(&i) {
                sets.insert(g);
                members.extend(ex.groups[g].iter().copied());
            }
        }
        members.sort();
        members.dedup();
        // A cluster that is just one exact set is already reported as exact.
        let distinct_content = members.iter().map(|m| exact_of.get(m).map(|g| *g as isize).unwrap_or(-(*m as isize) - 1)).collect::<HashSet<_>>();
        if distinct_content.len() < 2 {
            continue;
        }
        for g in &sets {
            absorbed[*g] = true;
        }
        let exact_sets = members.iter().map(|m| exact_of.get(m).map(|g| *g as u32 + 1).unwrap_or(0)).collect();
        groups.push(Group { id: 0, kind: MatchKind::Similar, score, category: cat, members, exact_sets, detector: det.to_string() });
    }
    if opts.modes.exact {
        for (gi, g) in ex.groups.iter().enumerate() {
            if absorbed[gi] {
                continue;
            }
            groups.push(Group {
                id: 0,
                kind: MatchKind::Exact,
                score: 100,
                category: files[g[0]].category,
                members: g.clone(),
                exact_sets: vec![1; g.len()],
                detector: "content".into(),
            });
        }
    }
    // Groups made only of reference files need no action; keep them out of the results.
    groups.retain(|g| g.members.iter().any(|&m| !files[m].reference));
    groups.sort_by_key(|g| {
        let total: u64 = g.members.iter().map(|&m| files[m].size).sum();
        let max = g.members.iter().map(|&m| files[m].size).max().unwrap_or(0);
        std::cmp::Reverse(total - max)
    });
    for (i, g) in groups.iter_mut().enumerate() {
        g.id = i;
    }
    result.folders = find_duplicate_folders(&files, &ex.groups, &opts.roots, &outside);
    result.files = files;
    result.groups = groups;
    result.stats.elapsed_ms = t0.elapsed().as_millis() as u64;
    if cancel.load(Ordering::Relaxed) {
        result.notes.push("Scan was cancelled; results are partial.".into());
    }
    progress(Progress { stage: Stage::Done, done: 1, total: 1, bytes: result.stats.bytes_hashed, files_seen: result.stats.files_seen });
    result
}

/// Folders whose complete contents (as seen by the scan) match another folder's.
/// Each file's identity is its exact group; a folder holding any unique file can't be a duplicate.
/// Signatures are order-free sums of hashed identities, so names and layout don't matter.
/// Folders whose whole contents are duplicated elsewhere. `incomplete` lists folders with entries
/// the scan left out: they, and the folders holding them, are never reported.
pub fn find_duplicate_folders(files: &[FileEntry], exact: &[Vec<usize>], roots: &[Root], outside: &crate::scan::Outside) -> Vec<FolderGroup> {
    use std::path::{Path, PathBuf};
    let mut id_of: HashMap<usize, usize> = HashMap::new();
    for (gi, g) in exact.iter().enumerate() {
        for &m in g {
            id_of.insert(m, gi);
        }
    }
    #[derive(Default)]
    struct Acc {
        s1: u64,
        s2: u64,
        n: u64,
        bytes: u64,
        unique: bool,
    }
    let mix = |x: u64, seed: u64| {
        let mut h = x.wrapping_add(seed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 29;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^ (h >> 32)
    };
    let root_paths: Vec<&Path> = roots.iter().map(|r| r.path.as_path()).collect();
    let mut acc: HashMap<PathBuf, Acc> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        let id = id_of.get(&i).copied();
        let mut d = f.path.parent();
        while let Some(dir) = d {
            let a = acc.entry(dir.to_path_buf()).or_default();
            match id {
                Some(g) => {
                    a.s1 = a.s1.wrapping_add(mix(g as u64, 1));
                    a.s2 = a.s2.wrapping_add(mix(g as u64, 2));
                }
                None => a.unique = true,
            }
            a.n += 1;
            a.bytes += f.size;
            if root_paths.contains(&dir) {
                break;
            }
            d = dir.parent();
        }
    }
    // A link counts like a file whose content is its target (other seeds keep the two apart).
    for (dir, target) in &outside.links {
        let mut d = Some(dir.as_path());
        while let Some(dir) = d {
            let a = acc.entry(dir.to_path_buf()).or_default();
            a.s1 = a.s1.wrapping_add(mix(*target, 3));
            a.s2 = a.s2.wrapping_add(mix(*target, 4));
            a.n += 1;
            if root_paths.contains(&dir) {
                break;
            }
            d = dir.parent();
        }
    }
    for dir in &outside.incomplete {
        let mut d = Some(dir.as_path());
        while let Some(dir) = d {
            acc.entry(dir.to_path_buf()).or_default().unique = true;
            if root_paths.contains(&dir) {
                break;
            }
            d = dir.parent();
        }
    }
    let mut by_sig: HashMap<(u64, u64, u64, u64), Vec<PathBuf>> = HashMap::new();
    for (dir, a) in acc {
        if !a.unique && a.n >= 1 && a.bytes > 0 {
            by_sig.entry((a.s1, a.s2, a.n, a.bytes)).or_default().push(dir);
        }
    }
    let sigs: Vec<(Vec<PathBuf>, u64, u64)> = by_sig.into_iter().filter(|(_, v)| v.len() >= 2).map(|((_, _, n, b), v)| (v, n, b)).collect();
    // Every folder with a duplicated signature, before nesting is collapsed.
    let index: HashMap<PathBuf, usize> = sigs.iter().enumerate().flat_map(|(gi, (v, _, _))| v.iter().map(move |d| (d.clone(), gi))).collect();
    let mut groups: Vec<(Vec<PathBuf>, u64, u64)> = Vec::new();
    let mut keep: Vec<bool> = Vec::new();
    for (gi, (mut v, n, b)) in sigs.into_iter().enumerate() {
        v.sort();
        // A folder nested inside another member is the same content seen twice, not a copy.
        let all = v.clone();
        v.retain(|d| !all.iter().any(|o| o != d && d.starts_with(o)));
        if v.len() < 2 {
            continue;
        }
        // Drop a group whose folders all sit inside folders of one other duplicated group:
        // the bigger folders already cover them.
        let parents: HashSet<Option<usize>> = v.iter().map(|d| d.parent().and_then(|p| index.get(p).copied()).filter(|pg| *pg != gi)).collect();
        keep.push(!(parents.len() == 1 && parents.iter().next().unwrap().is_some()));
        groups.push((v, n, b));
    }
    let mut out: Vec<FolderGroup> =
        groups.drain(..).zip(keep).filter(|(_, k)| *k).map(|((dirs, files, bytes), _)| FolderGroup { dirs, files, bytes }).collect();
    out.sort_by_key(|g| std::cmp::Reverse(g.bytes * (g.dirs.len() as u64 - 1)));
    out
}

#[cfg(test)]
mod pressure_tests {
    use super::memory_tight;

    #[test]
    fn low_priority_threads_run_in_the_idle_class() {
        let policy = std::thread::spawn(|| {
            super::lower_priority();
            unsafe { libc::sched_getscheduler(0) }
        })
        .join()
        .unwrap();
        assert_eq!(policy, libc::SCHED_IDLE);
    }

    #[test]
    fn slows_down_when_short_and_recovers_with_hysteresis() {
        let total = 16_000_000; // kB
        assert!(!memory_tight(false, (8_000_000, total, 0.0)), "plenty of memory");
        assert!(memory_tight(false, (700_000, total, 0.0)), "under 5% available");
        assert!(memory_tight(false, (8_000_000, total, 25.0)), "tasks stalling on memory");
        // Once slowed, 7% available is not yet enough to speed up again; 12% and calm is.
        assert!(memory_tight(true, (1_100_000, total, 0.0)));
        assert!(memory_tight(true, (2_000_000, total, 5.0)));
        assert!(!memory_tight(true, (2_000_000, total, 0.5)));
    }
}
