//! End-to-end checks of the safety invariants from the PRD.
use deduper_core::exec::{execute, undo, Journal};
use deduper_core::plan::{build_plan, Action};
use deduper_core::rules::{auto_select, default_rules, has_copy_marker, Selection};
use deduper_core::{engine, MatchKind, Modes, Root, ScanOptions, ScanResult};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

fn write(p: &Path, data: &[u8]) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn blob(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

fn scan(roots: Vec<Root>) -> ScanResult {
    let opts = ScanOptions { roots, cache_path: None, min_size: 1, modes: Modes::default(), ..Default::default() };
    engine::scan(&opts, &AtomicBool::new(false), &|_| {})
}

fn root(p: &Path, reference: bool) -> Root {
    Root { path: p.to_path_buf(), reference }
}

#[test]
fn finds_exact_duplicates_and_skips_links() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(&d.join("a/one.bin"), &blob(1, 50_000));
    write(&d.join("b/one copy.bin"), &blob(1, 50_000));
    write(&d.join("c/same-size-different.bin"), &blob(2, 50_000));
    // Same head and tail, different middle: partial hash must not be enough.
    let mut tricky = blob(1, 50_000);
    tricky[25_000] ^= 0xFF;
    write(&d.join("c/tricky.bin"), &tricky);
    write(&d.join("unique.bin"), &blob(3, 1234));
    fs::hard_link(d.join("a/one.bin"), d.join("a/one-hardlink.bin")).unwrap();
    std::os::unix::fs::symlink(d.join("a/one.bin"), d.join("a/one-symlink.bin")).unwrap();

    let r = scan(vec![root(d, false)]);
    assert_eq!(r.groups.len(), 1, "groups: {:?}", r.groups);
    let g = &r.groups[0];
    assert_eq!(g.kind, MatchKind::Exact);
    let names: Vec<String> = g.members.iter().map(|&m| r.files[m].path.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.contains(&"one.bin".to_string()));
    assert!(names.contains(&"one copy.bin".to_string()));
    assert!(!names.iter().any(|n| n.contains("symlink")), "symlinks are never followed");
    assert!(!names.iter().any(|n| n.contains("tricky")), "byte difference in the middle must split the group");
    assert_eq!(r.already_linked.len(), 1, "hardlinks are reported as already linked");
}

#[test]
fn plan_never_removes_last_copy_or_protected_files() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(&d.join("lib/photo.jpg"), &blob(9, 20_000));
    write(&d.join("dl/photo.jpg"), &blob(9, 20_000));
    let r = scan(vec![root(&d.join("lib"), true), root(&d.join("dl"), false)]);
    assert_eq!(r.groups.len(), 1);

    // Marking every member is refused.
    let mut sel = Selection::empty(&r);
    for &m in &r.groups[0].members {
        sel.marked[m] = true;
    }
    assert!(build_plan(&r, &sel, Action::Trash, false).is_err());

    // Marking the protected copy is refused.
    let mut sel = Selection::empty(&r);
    let prot = r.groups[0].members.iter().copied().find(|&m| r.files[m].reference).unwrap();
    let other = r.groups[0].members.iter().copied().find(|&m| !r.files[m].reference).unwrap();
    sel.keeper[0] = other;
    sel.marked[prot] = true;
    assert!(build_plan(&r, &sel, Action::Trash, false).is_err());

    // Auto select keeps the protected copy and marks the other.
    let sel = auto_select(&r, &default_rules(), false);
    assert_eq!(sel.keeper[0], prot);
    assert!(sel.marked[other]);
    assert!(!sel.marked[prot]);
}

#[test]
fn move_then_undo_round_trips() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(&d.join("x/a.txt"), &blob(4, 9_000));
    write(&d.join("y/a (1).txt"), &blob(4, 9_000));
    let r = scan(vec![root(&d.join("x"), false), root(&d.join("y"), false)]);
    let sel = auto_select(&r, &default_rules(), false);
    let dest = d.join("dupes-found");
    let plan = build_plan(&r, &sel, Action::MoveTo(dest.clone()), false).unwrap();
    assert_eq!(plan.ops.len(), 1);
    assert!(plan.ops[0].src.ends_with("a (1).txt"), "the copy-marked name is the one moved");
    let mut j = Journal::open(&d.join("journal.db")).unwrap();
    let rep = execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).unwrap();
    assert_eq!(rep.done, 1);
    assert!(!d.join("y/a (1).txt").exists());
    assert!(plan.ops[0].dst.as_ref().unwrap().exists());
    assert!(dest.join(&plan.batch).join("MANIFEST.jsonl").exists());

    let u = undo(&mut j, rep.batch_id).unwrap();
    assert_eq!(u.restored, 1);
    assert_eq!(fs::read(d.join("y/a (1).txt")).unwrap(), blob(4, 9_000));
}

#[test]
fn files_changed_after_scan_are_skipped() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(&d.join("p/a.bin"), &blob(5, 8_000));
    write(&d.join("q/b.bin"), &blob(5, 8_000));
    let r = scan(vec![root(d, false)]);
    let sel = auto_select(&r, &default_rules(), false);
    let plan = build_plan(&r, &sel, Action::Delete, false).unwrap();
    // Change the marked file after the scan.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&plan.ops[0].src, b"user edited this").unwrap();
    let mut j = Journal::open(&d.join("journal.db")).unwrap();
    let rep = execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).unwrap();
    assert_eq!(rep.done, 0);
    assert_eq!(rep.skipped.len(), 1);
    assert!(plan.ops[0].src.exists());
}

#[test]
fn similar_groups_cannot_be_permanently_deleted() {
    use deduper_core::{Category, Group};
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(&d.join("a.jpg"), &blob(6, 5_000));
    write(&d.join("b.jpg"), &blob(7, 4_000));
    let mut r = scan(vec![root(d, false)]);
    assert!(r.groups.is_empty());
    r.groups.push(Group { id: 0, kind: MatchKind::Similar, score: 95, category: Category::Photo, members: vec![0, 1], exact_sets: vec![0, 0], detector: "photo".into() });
    let mut sel = Selection::empty(&r);
    sel.keeper[0] = 0;
    sel.marked[1] = true;
    assert!(build_plan(&r, &sel, Action::Delete, false).is_err());
    assert!(build_plan(&r, &sel, Action::Hardlink, false).is_err());
    assert!(build_plan(&r, &sel, Action::Trash, false).is_ok());
}

#[test]
fn trash_and_undo() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    std::env::set_var("XDG_DATA_HOME", d.join("data"));
    write(&d.join("m/a.bin"), &blob(8, 7_000));
    write(&d.join("n/a.bin"), &blob(8, 7_000));
    let r = scan(vec![root(&d.join("m"), false), root(&d.join("n"), false)]);
    let sel = auto_select(&r, &default_rules(), false);
    let plan = build_plan(&r, &sel, Action::Trash, false).unwrap();
    let mut j = Journal::open(&d.join("journal.db")).unwrap();
    let rep = execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).unwrap();
    assert_eq!(rep.done, 1);
    let info = fs::read_dir(d.join("data/Trash/info")).unwrap().count();
    assert_eq!(info, 1);
    let u = undo(&mut j, rep.batch_id).unwrap();
    assert_eq!(u.restored, 1);
    assert_eq!(fs::read_dir(d.join("data/Trash/info")).unwrap().count(), 0);
}

#[test]
fn copy_markers() {
    for (name, yes) in [("IMG_1 (1).jpg", true), ("Copy of report.pdf", true), ("report - Copy.docx", true), ("song (live).mp3", false), ("photo.jpg", false), ("notes_copy.txt", true)] {
        assert_eq!(has_copy_marker(Path::new(name)), yes, "{}", name);
    }
}
