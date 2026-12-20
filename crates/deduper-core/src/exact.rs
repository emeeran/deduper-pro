//! Exact duplicate pipeline: size buckets -> inode collapse -> partial xxHash3 -> full BLAKE3.
use crate::cache::{Cache, Kind};
use crate::category;
use crate::model::{Category, FileEntry, Progress, ScanStats, Stage};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const BLOCK: usize = 4096;
const BUF: usize = 1 << 20;

/// What one read of a file's samples gives.
pub struct HeadRead {
    /// xxHash3 of the head, tail and (for files > 1 MiB) a middle block: of the whole file when
    /// it is at most three blocks long.
    pub partial: u64,
    /// BLAKE3 of the whole file, when the samples covered all of it.
    pub full: Option<[u8; 32]>,
    /// Type from the first bytes and the extension.
    pub category: Category,
}

/// Reads a file's samples once: partial hash, type and, for small files, the full hash.
pub fn partial_read(path: &Path, size: u64) -> std::io::Result<HeadRead> {
    let ext = category::ext_lower(path);
    let detect = |head: &[u8]| category::by_magic(&head[..head.len().min(category::HEAD_LEN)], &ext).unwrap_or_else(|| category::by_extension(&ext));
    if size <= (BLOCK * 3) as u64 {
        // Sized from the walk (no fstat); one byte more shows a file that grew since.
        let mut data = vec![0u8; size as usize + 1];
        let n = read_full(&mut File::open(path)?, &mut data)?;
        data.truncate(n);
        // A file that changed since it was listed is hashed again in full, as any other file.
        let full = (data.len() as u64 == size).then(|| *blake3::hash(&data).as_bytes());
        return Ok(HeadRead { partial: xxhash_rust::xxh3::xxh3_64(&data), full, category: detect(&data) });
    }
    let f = open_for_samples(path)?;
    let mut buf = vec![0u8; BLOCK * 3];
    let mut n = read_full_at(&f, &mut buf[..BLOCK], 0)?;
    let category = detect(&buf[..n]);
    if size > 1 << 20 {
        n += read_full_at(&f, &mut buf[n..n + BLOCK], size / 2)?;
    }
    n += read_full_at(&f, &mut buf[n..n + BLOCK], size - BLOCK as u64)?;
    Ok(HeadRead { partial: xxhash_rust::xxh3::xxh3_64(&buf[..n]), full: None, category })
}

/// Opens a file to read a few small pieces of it, with readahead off: the kernel would otherwise
/// read on past each piece, several times its size on a local disk and up to the mount's `rsize`
/// (often 4 MiB) on a network share.
pub fn open_for_samples(path: &Path) -> std::io::Result<File> {
    let f = File::open(path)?;
    fadvise(&f, libc::POSIX_FADV_RANDOM);
    Ok(f)
}

/// Type of a file from its first bytes and its extension.
pub fn sniff(path: &Path) -> std::io::Result<Category> {
    let mut head = [0u8; category::HEAD_LEN];
    let n = read_full_at(&open_for_samples(path)?, &mut head, 0)?;
    Ok(category::detect(path, &head[..n]))
}

/// Cached partial value: the hash, then the type as one byte (rows from before 0.2.9 have no type).
fn partial_to_bytes(h: u64, c: Category) -> Vec<u8> {
    let mut v = h.to_le_bytes().to_vec();
    v.push(category::to_byte(c));
    v
}
fn partial_from_bytes(v: &[u8]) -> Option<(u64, Option<Category>)> {
    match v.len() {
        8 => Some((u64::from_le_bytes(v.try_into().ok()?), None)),
        9 => Some((u64::from_le_bytes(v[..8].try_into().ok()?), category::from_byte(v[8]))),
        _ => None,
    }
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

/// Fills `buf` from `offset` (fewer bytes at the end of the file), without moving the file position.
fn read_full_at(f: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    let mut off = 0;
    while off < buf.len() {
        let r = f.read_at(&mut buf[off..], offset + off as u64)?;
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

/// Full BLAKE3 hash, reading the file in order. Large files are read 8 MiB at a time and each
/// piece is hashed on every worker (BLAKE3's tree mode). The file is read, not mapped: a mapped
/// file that shrinks while it is hashed (on a NAS, a download in progress) kills the process.
pub fn full_hash(path: &Path, size: u64) -> std::io::Result<[u8; 32]> {
    let mut f = File::open(path)?;
    fadvise(&f, libc::POSIX_FADV_SEQUENTIAL);
    let mut hasher = blake3::Hasher::new();
    if size >= 64 << 20 {
        // Two buffers: the next piece is read while this one is hashed.
        let (mut cur, mut next) = (vec![0u8; 8 << 20], vec![0u8; 8 << 20]);
        let mut n = read_full(&mut f, &mut cur)?;
        while n > 0 {
            let (read, _) = rayon::join(|| read_full(&mut f, &mut next), || hasher.update_rayon(&cur[..n]));
            n = read?;
            std::mem::swap(&mut cur, &mut next);
        }
    } else {
        let mut buf = vec![0u8; BUF.min(size as usize + 1).max(BLOCK)];
        loop {
            let n = read_full(&mut f, &mut buf)?;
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
    /// Files whose first bytes, read for the partial hash, give another type than the one the
    /// walker gave them from the extension.
    pub categories: Vec<(usize, Category)>,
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

    // 1. Size buckets and 2. inode collapse, from one sorted list of indices (no list per size
    // or per inode: a large tree has hundreds of thousands of each). One representative per
    // content id is read; hardlinked paths share its result.
    let mut order: Vec<u32> = (0..files.len() as u32).collect();
    let key = |i: u32| (files[i as usize].size, files[i as usize].content_id(i as usize));
    order.sort_unstable_by_key(|&i| key(i));
    let mut linked = Vec::new();
    // Every path of a representative, for those that have more than one.
    let mut links_of: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut flat: Vec<usize> = Vec::new();
    for same_size in order.chunk_by(|&a, &b| files[a as usize].size == files[b as usize].size) {
        if same_size.len() < 2 {
            continue;
        }
        let start = flat.len();
        for same in same_size.chunk_by(|&a, &b| key(a) == key(b)) {
            let rep = same[0] as usize;
            if same.len() > 1 {
                let v: Vec<usize> = same.iter().map(|&i| i as usize).collect();
                linked.push(v.clone());
                links_of.insert(rep, v);
            }
            flat.push(rep);
        }
        if flat.len() - start < 2 {
            flat.truncate(start);
        }
    }
    drop(order);
    let paths_of = |r: usize| links_of.get(&r).cloned().unwrap_or_else(|| vec![r]);
    stats.candidates_after_size = flat.len() as u64;

    // 3. Partial hash.
    let done = AtomicU64::new(0);
    let hits = AtomicU64::new(0);
    let bytes = AtomicU64::new(0);
    if disk_order {
        // Only files that must really be read are put in on-disk order; cached ones cost nothing.
        let (cached, uncached): (Vec<usize>, Vec<usize>) =
            flat.iter().partition(|&&i| cache.get(&files[i], Kind::Partial).is_some_and(|v| partial_from_bytes(&v).is_some()));
        let mut keyed: Vec<(u64, usize)> =
            uncached.iter().map(|&i| (crate::paths::physical_offset(&files[i].path.to_path_buf()).unwrap_or(u64::MAX), i)).collect();
        keyed.sort();
        flat = cached.into_iter().chain(keyed.into_iter().map(|(_, i)| i)).collect();
    }
    // In `flat` order. The full hash of a small file comes boxed: most files have none.
    type Partial = Result<(u64, Option<Category>, Option<Box<[u8; 32]>>), String>;
    let partial: Vec<Partial> = flat
        .par_iter()
        .map(|&i| {
            crate::engine::pause_point(cancel);
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let f = &files[i];
            let r = if let Some((h, mut c)) = cache.get(f, Kind::Partial).and_then(|v| partial_from_bytes(&v)) {
                hits.fetch_add(1, Ordering::Relaxed);
                // Rows from older versions carry no type: one with no type from its extension
                // either gets it from its first bytes, once.
                if c.is_none() && f.category == Category::Other {
                    if let Ok(t) = sniff(&f.path.to_path_buf()) {
                        cache.put(f, Kind::Partial, partial_to_bytes(h, t));
                        c = Some(t);
                    }
                }
                Ok((h, c, None))
            } else {
                let r = partial_read(&f.path.to_path_buf(), f.size).map_err(|e| e.to_string());
                if let Ok(h) = &r {
                    cache.put(f, Kind::Partial, partial_to_bytes(h.partial, h.category));
                    if let Some(full) = h.full {
                        cache.put(f, Kind::Full, full.to_vec());
                    }
                    bytes.fetch_add((BLOCK * 3).min(f.size as usize) as u64, Ordering::Relaxed);
                }
                r.map(|h| (h.partial, Some(h.category), h.full.map(Box::new)))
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
            r
        })
        .collect();
    stats.partial_hashed = flat.len() as u64;
    let mut categories = Vec::new();
    // (size, partial hash, place in `flat`), sorted so that collisions sit together.
    let mut keyed: Vec<(u64, u64, u32)> = Vec::with_capacity(partial.len());
    for (p, r) in partial.iter().enumerate() {
        let i = flat[p];
        match r {
            Ok((h, c, _)) => {
                // Hardlinked paths share the content, so they share the type.
                if let Some(c) = *c {
                    match links_of.get(&i) {
                        Some(all) => categories.extend(all.iter().filter(|&&m| files[m].category != c).map(|&m| (m, c))),
                        None if files[i].category != c => categories.push((i, c)),
                        None => {}
                    }
                }
                keyed.push((files[i].size, *h, p as u32));
            }
            Err(e) if e != "cancelled" => errors.push((files[i].path.to_path_buf(), e.clone())),
            Err(_) => {}
        }
    }
    keyed.sort_unstable();

    // 4. Full hash for partial collisions, in `flat` order (on-disk order when asked for). Small
    // files were read whole for the partial hash and are not read again.
    let mut need_full: Vec<u32> = keyed.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)).filter(|c| c.len() > 1).flatten().map(|k| k.2).collect();
    drop(keyed);
    need_full.sort_unstable();
    let total_bytes: u64 = need_full.iter().map(|&p| files[flat[p as usize]].size).sum();
    let done = AtomicU64::new(0);
    let fb = AtomicU64::new(0);
    let full: Vec<(usize, Result<[u8; 32], String>)> = need_full
        .par_iter()
        .map(|&p| {
            let i = flat[p as usize];
            crate::engine::pause_point(cancel);
            if cancel.load(Ordering::Relaxed) {
                return (i, Err("cancelled".into()));
            }
            let f = &files[i];
            let r = if let Ok((_, _, Some(h))) = &partial[p as usize] {
                Ok(**h)
            } else if let Some(v) = cache.get(f, Kind::Full).filter(|v| v.len() == 32) {
                hits.fetch_add(1, Ordering::Relaxed);
                Ok(v.try_into().unwrap())
            } else {
                let r = full_hash(&f.path.to_path_buf(), f.size).map_err(|e| e.to_string());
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

    drop(partial);
    let mut by_full: Vec<([u8; 32], usize)> = Vec::with_capacity(full.len());
    for (i, r) in full {
        match r {
            Ok(h) => by_full.push((h, i)),
            Err(e) if e != "cancelled" => errors.push((files[i].path.to_path_buf(), e)),
            Err(_) => {}
        }
    }
    by_full.sort_unstable();
    let mut groups: Vec<Vec<usize>> = by_full
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|v| v.len() > 1)
        .map(|reps| {
            // Expand representatives back to every path (hardlinked paths stay together in one group).
            let mut all: Vec<usize> = reps.iter().flat_map(|r| paths_of(r.1)).collect();
            all.sort();
            all
        })
        .collect();
    groups.sort_by_key(|g| std::cmp::Reverse(files[g[0]].size * (g.len() as u64 - 1)));
    ExactOutput { groups, linked, categories, errors }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileEntry;

    fn entry(path: &Path, ino: u64, nlink: u32) -> FileEntry {
        FileEntry {
            path: path.into(),
            size: std::fs::metadata(path).unwrap().len(),
            dev: 7,
            ino,
            nlink,
            mtime_ns: 0,
            ctime_ns: 0,
            mode: 0o644,
            category: Category::Other,
            reference: false,
            root: 0,
            media: Default::default(),
            remote_hashes: Box::default(),
        }
    }

    fn exact_groups(files: &[FileEntry]) -> Vec<Vec<usize>> {
        let out = find_exact(files, &Cache::disabled(), &AtomicBool::new(false), &mut ScanStats::default(), &|_| {}, false);
        out.groups
    }

    #[test]
    fn a_reused_inode_number_does_not_make_different_files_duplicates() {
        // Some FUSE and network mounts hand out the same inode number to unrelated files.
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, vec![1u8; 50_000]).unwrap();
        std::fs::write(&b, vec![2u8; 50_000]).unwrap();
        assert!(exact_groups(&[entry(&a, 42, 1), entry(&b, 42, 1)]).is_empty());
        // With a real copy of `a` around, `b` must not ride along into its group unread.
        let copy = d.path().join("copy");
        std::fs::write(&copy, vec![1u8; 50_000]).unwrap();
        assert_eq!(exact_groups(&[entry(&a, 42, 1), entry(&b, 42, 1), entry(&copy, 44, 1)]), vec![vec![0, 2]]);
        // Real hardlinks (more than one link) are still read once and listed together.
        let c = d.path().join("c");
        std::fs::hard_link(&a, &c).unwrap();
        let twin = d.path().join("twin");
        std::fs::write(&twin, vec![1u8; 50_000]).unwrap();
        let g = exact_groups(&[entry(&a, 42, 2), entry(&c, 42, 2), entry(&twin, 43, 1)]);
        assert_eq!(g, vec![vec![0, 1, 2]]);
    }
}
