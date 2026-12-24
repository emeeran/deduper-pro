//! End-to-end checks of the safety invariants from the PRD.
use deduper_core::exec::{execute, undo, Journal};
use deduper_core::plan::{build_plan, Action};
use deduper_core::rules::{auto_select, default_rules, has_copy_marker, Selection};
use deduper_core::{engine, tidy, MatchKind, Modes, Root, ScanOptions, ScanResult};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Under target/: macOS keeps its temporary folder in /private, which Deduper never changes.
fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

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
#[cfg(unix)]
fn finds_exact_duplicates_and_skips_links() {
    let t = tempdir();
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
    let t = tempdir();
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
    let t = tempdir();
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

/// Stopping a move part way: files before the stop are moved (and undoable), the rest are never
/// touched, and `reached` says where the run stopped so the app keeps those files in its results.
#[test]
fn cancelled_move_reports_where_it_stopped() {
    let t = tempdir();
    let d = t.path();
    for i in 0..6u8 {
        write(&d.join(format!("x/f{i}.bin")), &blob(10 + i, 5_000));
        write(&d.join(format!("y/f{i} (1).bin")), &blob(10 + i, 5_000));
    }
    let r = scan(vec![root(&d.join("x"), false), root(&d.join("y"), false)]);
    let sel = auto_select(&r, &default_rules(), false);
    let plan = build_plan(&r, &sel, Action::MoveTo(d.join("dupes-found")), false).unwrap();
    assert_eq!(plan.ops.len(), 6);
    let cancel = AtomicBool::new(false);
    let mut j = Journal::open(&d.join("journal.db")).unwrap();
    // Stop pressed as the third file comes up: it is not started.
    let rep = execute(&plan, &mut j, &cancel, &|done, _| {
        if done == 2 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    })
    .unwrap();
    assert!(rep.cancelled);
    assert_eq!(rep.reached, 2);
    assert_eq!(rep.done, 2);
    for (i, op) in plan.ops.iter().enumerate() {
        assert_eq!(op.src.exists(), i >= rep.reached, "{}", op.src.display());
    }
    let u = undo(&mut j, rep.batch_id).unwrap();
    assert_eq!(u.restored, 2);
    assert!(plan.ops.iter().all(|o| o.src.exists()));
}

#[test]
fn files_changed_after_scan_are_skipped() {
    let t = tempdir();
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
    let t = tempdir();
    let d = t.path();
    write(&d.join("a.jpg"), &blob(6, 5_000));
    write(&d.join("b.jpg"), &blob(7, 4_000));
    let mut r = scan(vec![root(d, false)]);
    assert!(r.groups.is_empty());
    r.groups.push(Group {
        id: 0,
        kind: MatchKind::Similar,
        score: 95,
        category: Category::Photo,
        members: vec![0, 1],
        exact_sets: vec![0, 0],
        detector: "photo".into(),
    });
    let mut sel = Selection::empty(&r);
    sel.keeper[0] = 0;
    sel.marked[1] = true;
    assert!(build_plan(&r, &sel, Action::Delete, false).is_err());
    assert!(build_plan(&r, &sel, Action::Hardlink, false).is_err());
    assert!(build_plan(&r, &sel, Action::Trash, false).is_ok());
}

#[test]
fn trash_and_undo() {
    let t = tempdir();
    let d = t.path();
    std::env::set_var("XDG_DATA_HOME", d.join("data"));
    // What the trash holds; on Windows that is the machine's own Recycle Bin, so not counted.
    let in_trash = |want: usize| {
        let dir = d.join(if cfg!(target_os = "macos") { ".Trash" } else { "data/Trash/info" });
        assert!(cfg!(windows) || fs::read_dir(dir).unwrap().count() == want, "expected {} files in the trash", want);
    };
    if cfg!(target_os = "macos") {
        std::env::set_var("HOME", d);
    }
    write(&d.join("m/a.bin"), &blob(8, 7_000));
    write(&d.join("n/a.bin"), &blob(8, 7_000));
    let r = scan(vec![root(&d.join("m"), false), root(&d.join("n"), false)]);
    let sel = auto_select(&r, &default_rules(), false);
    let plan = build_plan(&r, &sel, Action::Trash, false).unwrap();
    let mut j = Journal::open(&d.join("journal.db")).unwrap();
    let rep = execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).unwrap();
    assert_eq!(rep.done, 1);
    assert!(!plan.ops[0].src.exists());
    in_trash(1);
    let u = undo(&mut j, rep.batch_id).unwrap();
    assert_eq!(u.restored, 1);
    assert!(plan.ops[0].src.exists());
    in_trash(0);

    // Tidy trashes one item at a time.
    fs::create_dir_all(d.join("t/empty")).unwrap();
    let items = tidy::find(&ScanOptions { roots: vec![root(&d.join("t"), false)], ..Default::default() });
    assert_eq!(items.len(), 1);
    let rep = tidy::trash(&items, &mut j).unwrap();
    assert_eq!(rep.done, 1, "{:?}", rep.failed);
    assert!(!d.join("t/empty").exists());
    assert_eq!(undo(&mut j, rep.batch_id).unwrap().restored, 1);
    assert!(d.join("t/empty").exists());
    in_trash(0);
}

#[test]
fn copy_markers() {
    for (name, yes) in [
        ("IMG_1 (1).jpg", true),
        ("Copy of report.pdf", true),
        ("report - Copy.docx", true),
        ("song (live).mp3", false),
        ("photo.jpg", false),
        ("notes_copy.txt", true),
    ] {
        assert_eq!(has_copy_marker(Path::new(name)), yes, "{}", name);
    }
}

// ---------------------------------------------------------------- randomized invariants

/// Small deterministic PRNG (xorshift) so failures reproduce from the seed.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn content_hashes(dir: &Path) -> std::collections::HashMap<Vec<u8>, usize> {
    let mut m = std::collections::HashMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let t = e.file_type().unwrap();
            if t.is_dir() {
                stack.push(p);
            } else if t.is_file() {
                *m.entry(fs::read(&p).unwrap()).or_insert(0) += 1;
            }
        }
    }
    m
}

/// Random libraries, random selections, random rules and actions: whatever the user clicks,
/// build_plan must keep one copy per group, never touch protected files, and never permanently
/// delete or link a file that is not byte-identical. Executing and undoing must round-trip.
#[test]
fn randomized_plans_keep_every_content_and_undo_round_trips() {
    let mut executed = 0;
    for seed in 1..=80u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let t = tempdir();
        let lib = t.path().join("lib");
        let prot = t.path().join("protected");
        let n_contents = 2 + rng.below(6) as u8;
        for c in 0..n_contents {
            let copies = 1 + rng.below(4);
            let len = 2_000 + rng.below(20_000) as usize;
            for k in 0..copies {
                let dir = if rng.below(5) == 0 { &prot } else { &lib };
                write(&dir.join(format!("d{}/f{}_{}{}.bin", rng.below(3), c, k, if rng.below(3) == 0 { " (1)" } else { "" })), &blob(c, len));
            }
        }
        let _ = fs::create_dir_all(&prot);
        let before_lib = content_hashes(&lib);
        let before_prot = content_hashes(&prot);
        let r = scan(vec![root(&lib, false), root(&prot, true)]);
        let rules = default_rules();
        let mut sel = if rng.below(4) > 0 { auto_select(&r, &rules, true) } else { Selection::empty(&r) };
        // Random extra marks, including marking whole groups and keepers.
        for _ in 0..rng.below(3) {
            let f = rng.below(r.files.len() as u64) as usize;
            if f < sel.marked.len() {
                sel.marked[f] = !sel.marked[f];
            }
        }
        let action = match rng.below(4) {
            0 => Action::MoveTo(t.path().join("dupes")),
            1 => Action::Delete,
            2 => Action::Hardlink,
            _ => Action::Trash,
        };
        let plan = match build_plan(&r, &sel, action.clone(), false) {
            Ok(p) => p,
            Err(_) => continue, // refusing is always safe
        };
        // Invariants on the plan.
        for (gi, g) in r.groups.iter().enumerate() {
            let removed = plan.ops.iter().filter(|o| o.group == gi).count();
            assert!(removed < g.members.len(), "seed {}: group {} loses every copy", seed, gi);
        }
        for o in &plan.ops {
            assert!(!r.files[o.file].reference, "seed {}: protected file in plan", seed);
            if matches!(action, Action::Delete | Action::Hardlink) {
                assert!(o.exact, "seed {}: non-identical file in a destructive plan", seed);
            }
            assert_ne!(o.src, o.keeper, "seed {}: a file is its own keeper", seed);
        }
        if matches!(action, Action::Trash) {
            continue; // the test machine's Trash is not ours to fill
        }
        let jpath = t.path().join("journal.db");
        let mut j = Journal::open(&jpath).unwrap();
        let rep = execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).unwrap();
        executed += (rep.done > 0) as usize;
        // Every distinct content is still in the library or the protected folder.
        let after_lib = content_hashes(&lib);
        let after_prot = content_hashes(&prot);
        for k in before_lib.keys() {
            assert!(after_lib.contains_key(k) || after_prot.contains_key(k), "seed {}: a content vanished", seed);
        }
        assert_eq!(before_prot, after_prot, "seed {}: protected folder changed", seed);
        if !matches!(action, Action::Delete) && rep.done > 0 {
            undo(&mut j, rep.batch_id).unwrap();
            assert_eq!(content_hashes(&lib), before_lib, "seed {}: undo did not restore the library", seed);
        }
    }
    assert!(executed >= 20, "only {} random plans executed", executed);
}
