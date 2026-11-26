//! Exact duplicate pipeline: size buckets -> inode collapse -> partial xxHash3 -> full BLAKE3.
use crate::cache::{Cache, Kind};
use crate::model::{FileEntry, Progress, ScanStats, Stage};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const BLOCK: usize = 4096;
const BUF: usize = 1 << 20;

/// xxHash3 of the head, tail and (for files > 1 MiB) a middle block.
pub fn partial_hash(path: &Path, size: u64) -> std::io::Result<u64> {
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; BLOCK * 3];
    let mut n = 0;
    if size <= (BLOCK * 3) as u64 {
        f.read_to_end(&mut buf).map(|_| ())?;
        let data = &buf[BLOCK * 3..];
        return Ok(xxhash_rust::xxh3::xxh3_64(data));
    }
    n += read_full(&mut f, &mut buf[..BLOCK])?;
    if size > 1 << 20 {
        f.seek(SeekFrom::Start(size / 2))?;
        n += read_full(&mut f, &mut buf[n..n + BLOCK])?;
    }
    f.seek(SeekFrom::Start(size - BLOCK as u64))?;
    n += read_full(&mut f, &mut buf[n..n + BLOCK])?;
    Ok(xxhash_rust::xxh3::xxh3_64(&buf[..n]))
}

fn read_full(f: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut off = 0;
    while off < buf.len() {
        let r = f.read(&mut buf[off..])?;
        if r == 0 {
            break;
        }
        off += r;
    }
    Ok(off)
}

fn fadvise(f: &File, advice: libc::c_int) {
    unsafe {
        libc::posix_fadvise(f.as_raw_fd(), 0, 0, advice);
    }
}

/// Full BLAKE3 hash. Large files use mmap + BLAKE3's multithreaded tree mode.
pub fn full_hash(path: &Path, size: u64) -> std::io::Result<[u8; 32]> {
    let f = File::open(path)?;
    fadvise(&f, libc::POSIX_FADV_SEQUENTIAL);
    let mut hasher = blake3::Hasher::new();
    if size >= 64 << 20 {
        hasher.update_mmap_rayon(path)?;
    } else {
        let mut f2 = &f;
        let mut buf = vec![0u8; BUF.min(size as usize + 1).max(BLOCK)];
        loop {
            let n = f2.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    }
    // Don't push the user's working set out of the page cache.
    fadvise(&f, libc::POSIX_FADV_DONTNEED);
    Ok(*hasher.finalize().as_bytes())
}

/// Byte-for-byte comparison of two files.
pub fn files_identical(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut fa, mut fb) = (File::open(a)?, File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0u8; BUF], vec![0u8; BUF]);
    loop {
        let na = read_full(&mut fa, &mut ba)?;
        let nb = read_full(&mut fb, &mut bb)?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

pub struct ExactOutput {
    /// Groups of file indices with identical content (each group has distinct inodes).
    pub groups: Vec<Vec<usize>>,
    /// Groups of file indices that are hardlinks to one inode.
    pub linked: Vec<Vec<usize>>,
    pub errors: Vec<(std::path::PathBuf, String)>,
}

pub fn find_exact(
    files: &[FileEntry],
    cache: &Cache,
    cancel: &AtomicBool,
    stats: &mut ScanStats,
    progress: &(dyn Fn(Progress) + Sync),
    disk_order: bool,
) -> ExactOutput {
    let mut errors = Vec::new();
    progress(Progress { stage: Stage::SizeBucketing, done: 0, total: files.len() as u64, bytes: 0, files_seen: files.len() as u64 });

    // 1. Size buckets.
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        by_size.entry(f.size).or_default().push(i);
    }
    // 2. Inode collapse: one representative per (dev, ino).
    let mut linked = Vec::new();
    let mut candidates: Vec<Vec<usize>> = Vec::new(); // representatives per size
    let mut members_of: HashMap<usize, Vec<usize>> = HashMap::new();
    for (_, idxs) in by_size {
        if idxs.len() < 2 {
            continue;
        }
        let mut by_inode: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
        for i in idxs {
            by_inode.entry((files[i].dev, files[i].ino)).or_default().push(i);
        }
        let mut reps = Vec::new();
        for (_, v) in by_inode {
            if v.len() > 1 {
                linked.push(v.clone());
            }
            reps.push(v[0]);
            members_of.insert(v[0], v);
        }
        if reps.len() > 1 {
            candidates.push(reps);
        }
    }
    let cand_count: usize = candidates.iter().map(|c| c.len()).sum();
    stats.candidates_after_size = cand_count as u64;

    // 3. Partial hash.
    let done = AtomicU64::new(0);
    let hits = AtomicU64::new(0);
    let bytes = AtomicU64::new(0);
    let mut flat: Vec<usize> = candidates.iter().flatten().copied().collect();
    if disk_order {
        // Only files that must really be read are put in on-disk order; cached ones cost nothing.
        let (cached, uncached): (Vec<usize>, Vec<usize>) = flat.iter().partition(|&&i| cache.get(&files[i], Kind::Partial).is_some_and(|v| v.len() == 8));
        let mut keyed: Vec<(u64, usize)> = uncached.iter().map(|&i| (crate::paths::physical_offset(&files[i].path).unwrap_or(u64::MAX), i)).collect();
        keyed.sort();
        flat = cached.into_iter().chain(keyed.into_iter().map(|(_, i)| i)).collect();
    }
    let partial: Vec<(usize, Result<u64, String>)> = flat
        .par_iter()
        .map(|&i| {
            crate::engine::pause_point(cancel);
            if cancel.load(Ordering::Relaxed) {
                return (i, Err("cancelled".into()));
            }
            let f = &files[i];
            let r = if let Some(v) = cache.get(f, Kind::Partial).filter(|v| v.len() == 8) {
                hits.fetch_add(1, Ordering::Relaxed);
                Ok(u64::from_le_bytes(v.try_into().unwrap()))
            } else {
                let r = partial_hash(&f.path, f.size).map_err(|e| e.to_string());
                if let Ok(h) = r {
                    cache.put(f, Kind::Partial, h.to_le_bytes().to_vec());
                    bytes.fetch_add((BLOCK * 3).min(f.size as usize) as u64, Ordering::Relaxed);
                }
                r
            };
            let d = done.fetch_add(1, Ordering::Relaxed) + 1;
            if d.is_multiple_of(256) {
                progress(Progress {
                    stage: Stage::PartialHash,
                    done: d,
                    total: flat.len() as u64,
                    bytes: bytes.load(Ordering::Relaxed),
                    files_seen: files.len() as u64,
                });
            }
            (i, r)
        })
        .collect();
    stats.partial_hashed = flat.len() as u64;
    let mut by_partial: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
    for (i, r) in partial {
        match r {
            Ok(h) => by_partial.entry((files[i].size, h)).or_default().push(i),
            Err(e) if e != "cancelled" => errors.push((files[i].path.clone(), e)),
            Err(_) => {}
        }
    }

    // 4. Full hash for partial collisions. Small files whose partial hash covered the whole file skip this.
    let mut need_full: Vec<usize> = by_partial.values().filter(|v| v.len() > 1).flat_map(|v| v.iter().copied()).collect();
    if disk_order {
        let pos: HashMap<usize, usize> = flat.iter().enumerate().map(|(p, &i)| (i, p)).collect();
        need_full.sort_by_key(|i| pos.get(i).copied().unwrap_or(usize::MAX));
    }
    let total_bytes: u64 = need_full.iter().map(|&i| files[i].size).sum();
    let done = AtomicU64::new(0);
    let fb = AtomicU64::new(0);
    let full: Vec<(usize, Result<[u8; 32], String>)> = need_full
        .par_iter()
        .map(|&i| {
            crate::engine::pause_point(cancel);
            if cancel.load(Ordering::Relaxed) {
                return (i, Err("cancelled".into()));
            }
            let f = &files[i];
            let r = if let Some(v) = cache.get(f, Kind::Full).filter(|v| v.len() == 32) {
                hits.fetch_add(1, Ordering::Relaxed);
                Ok(v.try_into().unwrap())
            } else {
                let r = full_hash(&f.path, f.size).map_err(|e| e.to_string());
                if let Ok(h) = r {
                    cache.put(f, Kind::Full, h.to_vec());
                }
                r
            };
            let b = fb.fetch_add(f.size, Ordering::Relaxed) + f.size;
            let d = done.fetch_add(1, Ordering::Relaxed) + 1;
            progress(Progress { stage: Stage::FullHash, done: b, total: total_bytes, bytes: b, files_seen: d });
            (i, r)
        })
        .collect();
    stats.full_hashed = need_full.len() as u64;
    stats.bytes_hashed = bytes.load(Ordering::Relaxed) + total_bytes;
    stats.cache_hits = hits.load(Ordering::Relaxed);

    let mut by_full: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
    for (i, r) in full {
        match r {
            Ok(h) => by_full.entry(h).or_default().push(i),
            Err(e) if e != "cancelled" => errors.push((files[i].path.clone(), e)),
            Err(_) => {}
        }
    }
    let mut groups: Vec<Vec<usize>> = by_full
        .into_values()
        .filter(|v| v.len() > 1)
        .map(|reps| {
            // Expand representatives back to every path (hardlinked paths stay together in one group).
            let mut all: Vec<usize> = reps.iter().flat_map(|r| members_of[r].clone()).collect();
            all.sort();
            all
        })
        .collect();
    groups.sort_by_key(|g| std::cmp::Reverse(files[g[0]].size * (g.len() as u64 - 1)));
    ExactOutput { groups, linked, errors }
}
