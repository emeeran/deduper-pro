//! Duplicate folders: only folders whose whole contents match are reported, counting files the
//! scan itself skipped (too small, hidden, excluded).
use deduper_core::{engine, Root, ScanOptions};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn write(p: &Path, data: &[u8]) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn blob(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

/// Folders reported as duplicates, relative to `root`, each group sorted.
fn duplicate_folders(root: &Path) -> Vec<Vec<PathBuf>> {
    let opts = ScanOptions { roots: vec![Root { path: root.to_path_buf(), reference: false }], cache_path: None, ..Default::default() };
    let r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    let base = deduper_core::sys::canonical(root).unwrap();
    let mut out: Vec<Vec<PathBuf>> = r
        .folders
        .iter()
        .map(|g| {
            let mut v: Vec<PathBuf> = g.dirs.iter().map(|d| d.strip_prefix(&base).unwrap().to_path_buf()).collect();
            v.sort();
            v
        })
        .collect();
    out.sort();
    out
}

#[test]
fn identical_folders_are_reported() {
    let t = tempfile::tempdir().unwrap();
    for dir in ["a", "b"] {
        write(&t.path().join(dir).join("x.bin"), &blob(1, 20_000));
        write(&t.path().join(dir).join("y.bin"), &blob(2, 30_000));
    }
    assert_eq!(duplicate_folders(t.path()), vec![vec![PathBuf::from("a"), PathBuf::from("b")]]);
}

#[test]
#[cfg(unix)]
fn a_root_reached_through_a_link_still_reports_its_folders() {
    let t = tempfile::tempdir().unwrap();
    for dir in ["a", "b"] {
        write(&t.path().join("real").join(dir).join("x.bin"), &blob(1, 20_000));
    }
    std::os::unix::fs::symlink(t.path().join("real"), t.path().join("link")).unwrap();
    assert_eq!(duplicate_folders(&t.path().join("link")), vec![vec![PathBuf::from("a"), PathBuf::from("b")]]);
}

#[test]
fn a_folder_with_a_file_the_scan_skipped_is_not_a_duplicate() {
    let t = tempfile::tempdir().unwrap();
    for dir in ["small", "hidden", "plain"] {
        write(&t.path().join(dir).join("x.bin"), &blob(1, 20_000));
        write(&t.path().join(dir).join("y.bin"), &blob(2, 30_000));
    }
    // Under the default 1 KiB minimum, and hidden: both left out of the scan, yet unique.
    write(&t.path().join("small/note.txt"), b"only here");
    write(&t.path().join("hidden/.notes"), &blob(9, 5_000));
    assert_eq!(duplicate_folders(t.path()), Vec::<Vec<PathBuf>>::new());
}

#[test]
fn a_parent_holding_an_incomplete_folder_is_not_a_duplicate() {
    let t = tempfile::tempdir().unwrap();
    for dir in ["one/sub", "two/sub"] {
        write(&t.path().join(dir).join("x.bin"), &blob(1, 20_000));
    }
    write(&t.path().join("one/sub/tiny"), b"unique");
    assert_eq!(duplicate_folders(t.path()), Vec::<Vec<PathBuf>>::new());
}

#[test]
fn a_folder_that_lost_a_file_leaves_its_group() {
    let t = tempfile::tempdir().unwrap();
    for dir in ["a", "b", "c"] {
        write(&t.path().join(dir).join("x.bin"), &blob(1, 20_000));
        write(&t.path().join(dir).join("y.bin"), &blob(2, 30_000));
    }
    let opts = ScanOptions { roots: vec![Root { path: t.path().to_path_buf(), reference: false }], cache_path: None, ..Default::default() };
    let mut r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    assert_eq!(r.folders.len(), 1);
    assert_eq!(r.folders[0].dirs.len(), 3);
    let in_dir = |r: &deduper_core::ScanResult, d: &str| r.files.iter().position(|f| f.path.parent().unwrap().ends_with(d)).unwrap();

    // A file outside every reported folder changes nothing.
    r.forget_changed_folders([usize::MAX]);
    assert_eq!(r.folders[0].dirs.len(), 3);

    let f = in_dir(&r, "c");
    r.forget_changed_folders([f]);
    assert_eq!(r.folders.len(), 1);
    assert!(r.folders[0].dirs.iter().all(|d| !d.ends_with("c")));

    let f = in_dir(&r, "b");
    r.forget_changed_folders([f]);
    assert!(r.folders.is_empty());
}

#[test]
#[cfg(unix)]
fn folders_holding_the_same_links_are_copies_and_different_links_are_not() {
    let t = tempfile::tempdir().unwrap();
    for dir in ["a", "b", "c"] {
        write(&t.path().join(dir).join("x.bin"), &blob(1, 20_000));
    }
    // A copy keeps a link's text: a and b point at the same place, c somewhere else.
    std::os::unix::fs::symlink("/elsewhere/one", t.path().join("a/link")).unwrap();
    std::os::unix::fs::symlink("/elsewhere/one", t.path().join("b/link")).unwrap();
    std::os::unix::fs::symlink("/elsewhere/two", t.path().join("c/link")).unwrap();
    assert_eq!(duplicate_folders(t.path()), vec![vec![PathBuf::from("a"), PathBuf::from("b")]]);
}
