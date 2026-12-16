//! A scan reads as little of each file as it can: types come from extensions, and a file's
//! first bytes are read only when they can change the result.
use deduper_core::exact::partial_read;
use deduper_core::{engine, Category, Modes, Root, ScanOptions, ScanResult};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// A PNG header followed by `len` bytes of filler.
fn png(seed: u8, len: usize) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend((0..len).map(|i| (i as u8).wrapping_mul(17).wrapping_add(seed)));
    v
}

fn scan(dir: &Path, f: impl FnOnce(&mut ScanOptions)) -> ScanResult {
    let mut opts = ScanOptions { roots: vec![Root { path: dir.to_path_buf(), reference: false }], cache_path: None, min_size: 1, ..Default::default() };
    f(&mut opts);
    engine::scan(&opts, &AtomicBool::new(false), &|_| {})
}

fn category_of(r: &ScanResult, name: &str) -> Category {
    r.files.iter().find(|f| f.path.ends_with(name)).unwrap_or_else(|| panic!("{} not scanned", name)).category
}

#[test]
fn duplicates_are_typed_by_their_content() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    // Small (read whole) and large (read in samples) duplicates with misleading extensions.
    for (len, a, b) in [(500, "small.dat", "small copy.txt"), (200_000, "big.bin", "big copy.doc")] {
        fs::write(d.join(a), png(1, len)).unwrap();
        fs::write(d.join(b), png(1, len)).unwrap();
    }
    // A hardlink is typed with the content it shares.
    fs::hard_link(d.join("big.bin"), d.join("big link.zzz")).unwrap();
    let r = scan(d, |_| {});
    for name in ["small.dat", "small copy.txt", "big.bin", "big copy.doc", "big link.zzz"] {
        assert_eq!(category_of(&r, name), Category::Photo, "{}", name);
    }
    assert_eq!(r.groups.len(), 2);
    assert!(r.groups.iter().all(|g| g.category == Category::Photo));
}

#[test]
fn a_type_filter_still_finds_files_with_unknown_extensions() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    fs::write(d.join("lonely.dat"), png(2, 3000)).unwrap();
    fs::write(d.join("notes.txt"), b"plain words, nothing more to see here").unwrap();
    let r = scan(d, |o| {
        o.modes = Modes { exact: false, photos: true, ..Default::default() };
        o.categories = vec![Category::Photo];
    });
    assert_eq!(category_of(&r, "lonely.dat"), Category::Photo);
    assert!(!r.files.iter().any(|f| f.path.ends_with("notes.txt")), "the filter let a document through");
}

#[test]
fn small_files_are_hashed_whole_in_one_read() {
    let t = tempfile::tempdir().unwrap();
    for len in [1usize, 4096, 12_288] {
        let p = t.path().join(format!("f{}.dat", len));
        let data = png(3, len);
        fs::write(&p, &data).unwrap();
        let h = partial_read(&p, data.len() as u64).unwrap();
        if data.len() <= 12_288 {
            assert_eq!(h.full, Some(*blake3::hash(&data).as_bytes()), "len {}", data.len());
        } else {
            assert_eq!(h.full, None, "len {}", data.len());
        }
        assert_eq!(h.category, Category::Photo);
    }
    let p = t.path().join("big.dat");
    fs::write(&p, png(3, 50_000)).unwrap();
    assert_eq!(partial_read(&p, 50_008).unwrap().full, None);
}

#[test]
fn small_duplicates_that_differ_are_kept_apart() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let a = png(4, 2000);
    let mut b = a.clone();
    b[1000] ^= 1;
    fs::write(d.join("a.dat"), &a).unwrap();
    fs::write(d.join("a copy.dat"), &a).unwrap();
    fs::write(d.join("b.dat"), &b).unwrap();
    let r = scan(d, |_| {});
    assert_eq!(r.groups.len(), 1);
    assert_eq!(r.groups[0].members.len(), 2);
}
