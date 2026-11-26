//! Orchestrates a full scan: walk, exact pipeline, per-media similarity, grouping.
use crate::cache::{Cache, Kind};
use crate::exact;
use crate::model::*;
use crate::scan::Walker;
use crate::similar::{audio, docs, photo, video};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

pub fn scan(opts: &ScanOptions, cancel: &AtomicBool, progress: &(dyn Fn(Progress) + Sync)) -> ScanResult {
    let low = opts.low_priority;
    if low {
        lower_priority();
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(opts.threads.unwrap_or(0))
        .start_handler(move |_| {
            if low {
                lower_priority();
            }
        })
        .build();
    match pool {
        Ok(p) => p.install(|| scan_inner(opts, cancel, progress)),
        Err(_) => scan_inner(opts, cancel, progress),
    }
}

/// Nice 10 and the idle I/O class for the calling thread (Linux; errors are ignored).
fn lower_priority() {
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 10);
        // ioprio_set(IOPRIO_WHO_PROCESS, tid, IOPRIO_PRIO_VALUE(IOPRIO_CLASS_IDLE, 0))
        const IOPRIO_CLASS_IDLE: libc::c_long = 3;
        const IOPRIO_CLASS_SHIFT: libc::c_long = 13;
        libc::syscall(libc::SYS_ioprio_set, 1 as libc::c_long, tid as libc::c_long, IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT);
    }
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
                    files[i].media = m;
                }
                out.push((i, p));
            }
            Err(e) if e == "cancelled" => {}
            Err(e) => errors.push((files[i].path.clone(), e)),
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
    let (mut files, walk_errors) = walker.run(&|n, b| progress(Progress { stage: Stage::Walking, done: n, total: 0, bytes: b, files_seen: n }));
    result.errors.extend(walk_errors);
    result.stats.files_seen = files.len() as u64;
    result.stats.bytes_seen = files.iter().map(|f| f.size).sum();

    let cache = match &opts.cache_path {
        Some(p) => Cache::open(p),
        None => Cache::disabled(),
    };
    cache.preload(&files);

    // 2. Exact pipeline (also used to annotate byte-identical members of similar groups).
    let ex = exact::find_exact(&files, &cache, cancel, &mut result.stats, progress);
    result.errors.extend(ex.errors);
    result.already_linked = ex.linked;
    cache.flush();

    // Representatives per inode for media analysis; linked paths are re-attached afterwards.
    let mut inode_members: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        inode_members.entry((f.dev, f.ino)).or_default().push(i);
    }
    let reps_of = |cat: &[Category], files: &[FileEntry]| -> Vec<usize> {
        let mut seen = HashSet::new();
        (0..files.len()).filter(|&i| cat.contains(&files[i].category) && seen.insert((files[i].dev, files[i].ino))).collect()
    };

    let th = &opts.thresholds;
    let mut similar: Vec<(Vec<usize>, u8, Category, &'static str)> = Vec::new();
    let mut errs = Vec::new();
    let add_notes = |s: &str, notes: &mut Vec<String>| notes.push(s.to_string());

    if opts.modes.photos && !cancel.load(Ordering::Relaxed) {
        let idxs = reps_of(&[Category::Photo], &files);
        let items = analyze(&mut files, &idxs, &cache, Kind::Photo, Stage::Photos, cancel, progress, &mut errs,
            photo::PhotoPrint::from_bytes, |p| p.to_bytes(), |f| photo::fingerprint(&f.path));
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
                    let ra = crate::category::is_raw(&crate::category::ext_lower(&files[a].path));
                    let rb = crate::category::is_raw(&crate::category::ext_lower(&files[b].path));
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
        let items = analyze(&mut files, &idxs, &cache, Kind::Audio, Stage::Music, cancel, progress, &mut errs,
            audio::AudioPrint::from_bytes, |p| p.to_bytes(), |f| audio::fingerprint(&f.path));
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
            let items = analyze(&mut files, &idxs, &cache, Kind::Video, Stage::Videos, cancel, progress, &mut errs,
                video::VideoPrint::from_bytes, |p| p.to_bytes(), |f| video::fingerprint(&f.path));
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
                let e = crate::category::ext_lower(&files[i].path);
                matches!(e.as_str(), "txt" | "md" | "markdown" | "csv" | "tex" | "rtf" | "html" | "htm" | "docx" | "pptx" | "odt" | "odp" | "ods" | "epub" | "pdf" | "mobi" | "azw" | "azw3" | "prc" | "cbz")
            })
            .collect();
        let items = analyze(&mut files, &idxs, &cache, Kind::Doc, Stage::Documents, cancel, progress, &mut errs,
            docs::DocPrint::from_bytes, |p| p.to_bytes(), |f| docs::fingerprint(&f.path, f.category));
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
            let key = crate::rules::normalized_name(&f.path);
            if key.chars().filter(|c| c.is_alphabetic()).count() >= 4 {
                by_name.entry((f.category, key)).or_default().push(i);
            }
        }
        for v in by_name.into_values() {
            // Very common names ("image", "document") carry no signal.
            if v.len() >= 2 && v.len() <= 25 {
                let cat = files[v[0]].category;
                similar.push((v, 60, cat, "name"));
            }
        }
    }
    // "Could not analyze" entries are reported, never silently dropped.
    result.errors.extend(errs);

    // 3. Grouping.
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
            for &m in &inode_members[&(files[i].dev, files[i].ino)] {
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
    result.files = files;
    result.groups = groups;
    result.stats.elapsed_ms = t0.elapsed().as_millis() as u64;
    if cancel.load(Ordering::Relaxed) {
        result.notes.push("Scan was cancelled; results are partial.".into());
    }
    progress(Progress { stage: Stage::Done, done: 1, total: 1, bytes: result.stats.bytes_hashed, files_seen: result.stats.files_seen });
    result
}
