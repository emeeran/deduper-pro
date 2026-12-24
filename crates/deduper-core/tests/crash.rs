#![cfg(unix)]
//! A crash in the middle of a batch (the process aborted right after a file changed and before the
//! journal recorded it) must leave a batch that `undo` fully reverses. The journal records ops in
//! chunks, so after a crash many ops can still be "pending" although their files already changed.
//!
//! Each case runs the batch in a child process (this test binary re-run on itself) that aborts
//! through the `DEDUPER_TEST_CRASH_AFTER` hook, then checks and undoes it in the parent.
use deduper_core::exec::{execute, undo, Journal};
use deduper_core::plan::{build_plan, Action};
use deduper_core::rules::{auto_select, default_rules};
use deduper_core::{engine, Modes, Root, ScanOptions};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

const CHILD_DIR: &str = "DEDUPER_CRASH_TEST_DIR";
const CHILD_ACTION: &str = "DEDUPER_CRASH_TEST_ACTION";

/// Tests set XDG_DATA_HOME (where the Trash is); one at a time.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Under target/: macOS keeps its temporary folder in /private, which Deduper never changes.
fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// Trash into `dir`: `data/Trash`, or `.Trash` in the home folder on macOS.
fn use_trash_in(dir: &Path) {
    std::env::set_var("XDG_DATA_HOME", dir.join("data"));
    if cfg!(target_os = "macos") {
        std::env::set_var("HOME", dir);
    }
}

/// How many files, and records of files, are in that trash (macOS keeps no records).
fn trash_counts(dir: &Path) -> (usize, usize) {
    let count = |sub: &str| fs::read_dir(dir.join(sub)).unwrap().count();
    if cfg!(target_os = "macos") {
        (count(".Trash"), count(".Trash"))
    } else {
        (count("data/Trash/files"), count("data/Trash/info"))
    }
}

/// `pairs` files in `a/` with an identical copy of each in `b/`.
fn make_library(dir: &Path, pairs: usize) {
    for i in 0..pairs {
        let data = format!("file number {} ", i).repeat(200 + i % 7).into_bytes();
        for side in ["a", "b"] {
            let p = dir.join("lib").join(side).join(format!("f{:04}.bin", i));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, &data).unwrap();
        }
    }
}

fn action(name: &str, dir: &Path) -> Action {
    match name {
        "move" => Action::MoveTo(dir.join("dupes-found")),
        "trash" => Action::Trash,
        "delete" => Action::Delete,
        "hardlink" => Action::Hardlink,
        "symlink" => Action::Symlink,
        other => panic!("unknown action {}", other),
    }
}

/// Scan, auto-select and execute in this process (the child side).
fn run_batch(dir: &Path, act: &str) -> deduper_core::exec::ExecReport {
    use_trash_in(dir);
    let roots = ["a", "b"].iter().map(|s| Root { path: dir.join("lib").join(s), reference: false }).collect();
    let opts = ScanOptions { roots, cache_path: None, min_size: 1, modes: Modes::default(), ..Default::default() };
    let r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    let sel = auto_select(&r, &default_rules(), false);
    let plan = build_plan(&r, &sel, action(act, dir), false).unwrap();
    let mut j = Journal::open(&dir.join("journal.db")).unwrap();
    execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).unwrap()
}

/// Path -> (contents, is a plain file) for everything under `lib`.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, bool)> {
    fn walk(d: &Path, out: &mut BTreeMap<PathBuf, (Vec<u8>, bool)>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            let md = fs::symlink_metadata(&p).unwrap();
            if md.is_dir() {
                walk(&p, out);
            } else {
                let plain = md.is_file() && md.nlink() == 1;
                out.insert(p.clone(), (fs::read(&p).unwrap(), plain));
            }
        }
    }
    use std::os::unix::fs::MetadataExt;
    let mut out = BTreeMap::new();
    walk(&dir.join("lib"), &mut out);
    out
}

fn op_states(dir: &Path) -> BTreeMap<String, i64> {
    let c = rusqlite::Connection::open(dir.join("journal.db")).unwrap();
    let mut st = c.prepare("SELECT state, COUNT(*) FROM op GROUP BY state").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect()
}

fn batch_state(dir: &Path) -> String {
    let c = rusqlite::Connection::open(dir.join("journal.db")).unwrap();
    c.query_row("SELECT state FROM batch WHERE id=1", [], |r| r.get(0)).unwrap()
}

/// Run the batch in a child that aborts right after its `crash_after`-th file change.
fn crash_child(dir: &Path, act: &str, crash_after: usize) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child_entry", "--nocapture", "--test-threads", "1"])
        .env(CHILD_DIR, dir)
        .env(CHILD_ACTION, act)
        .env("DEDUPER_TEST_CRASH_AFTER", crash_after.to_string())
        .status()
        .unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(libc_sigabrt()), "{}: the child was expected to abort, got {:?}", act, status);
}

fn libc_sigabrt() -> i32 {
    6 // SIGABRT on Linux and macOS
}

/// The child side; does nothing when run as a normal test.
#[test]
fn crash_child_entry() {
    if let (Ok(dir), Ok(act)) = (std::env::var(CHILD_DIR), std::env::var(CHILD_ACTION)) {
        run_batch(Path::new(&dir), &act);
        panic!("the crash hook did not fire");
    }
}

fn crash_then_undo(act: &str, pairs: usize, crash_after: usize) {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let t = tempdir();
    let dir = t.path();
    use_trash_in(dir);
    make_library(dir, pairs);
    let before = snapshot(dir);
    crash_child(dir, act, crash_after);

    // Exactly `crash_after` files changed; everything else is untouched.
    let after = snapshot(dir);
    let changed = before.iter().filter(|(p, v)| after.get(*p) != Some(v)).count();
    // (A hard link changes both files: the keeper gains a link too.)
    let expect = if act == "hardlink" { 2 * crash_after } else { crash_after };
    assert_eq!(changed, expect, "{}: files changed before the crash", act);

    // Opening the journal marks the batch interrupted, and nothing it changed is lost from it.
    drop(Journal::open(&dir.join("journal.db")).unwrap());
    assert_eq!(batch_state(dir), "interrupted", "{}", act);
    let states = op_states(dir);
    let recorded: i64 = states.iter().filter(|(s, _)| *s == "done" || *s == "pending").map(|(_, n)| n).sum();
    assert!(recorded >= crash_after as i64, "{}: journal lost ops: {:?}", act, states);

    let mut j = Journal::open(&dir.join("journal.db")).unwrap();
    let u = undo(&mut j, 1).unwrap();
    assert_eq!(u.restored, crash_after, "{}: restored count (skipped: {:?})", act, u.skipped);
    assert!(u.skipped.is_empty(), "{}: {:?}", act, u.skipped);
    assert_eq!(snapshot(dir), before, "{}: the library was not restored", act);
    let states = op_states(dir);
    assert_eq!(states.get("undone").copied().unwrap_or(0), crash_after as i64, "{}: {:?}", act, states);
    assert_eq!(states.get("pending"), None, "{}: ops left pending: {:?}", act, states);
    if act == "trash" {
        assert_eq!(trash_counts(dir), (0, 0), "files or records left in the trash by undo");
    }
}

#[test]
fn crash_mid_batch_then_undo_restores_everything() {
    for act in ["move", "trash", "hardlink", "symlink"] {
        // Within the first chunk: every changed file is still "pending" in the journal.
        crash_then_undo(act, 12, 7);
    }
}

#[test]
fn crash_in_a_later_chunk_then_undo_restores_everything() {
    // 300 ops: the first chunk of 256 is recorded as done, the crash hits the second.
    crash_then_undo("move", 300, 280);
    crash_then_undo("trash", 300, 280);
}

#[test]
fn crash_mid_delete_is_recorded_truthfully() {
    let t = tempdir();
    let dir = t.path();
    make_library(dir, 12);
    crash_child(dir, "delete", 5);
    let mut j = Journal::open(&dir.join("journal.db")).unwrap();
    let u = undo(&mut j, 1).unwrap();
    assert_eq!(u.restored, 0, "a permanent delete cannot be undone");
    // The five deleted files are recorded as done; ops that never ran leave no row behind.
    let states = op_states(dir);
    assert_eq!(states.get("done"), Some(&5), "{:?}", states);
    assert_eq!(states.get("pending"), None, "{:?}", states);
    // Every content still has a copy.
    let snap = snapshot(dir);
    assert_eq!(snap.len(), 24 - 5);
    let mut contents: Vec<&Vec<u8>> = snap.values().map(|(c, _)| c).collect();
    contents.sort();
    contents.dedup();
    assert_eq!(contents.len(), 12);
}

#[test]
fn cancel_leaves_no_pending_rows() {
    let t = tempdir();
    let dir = t.path();
    make_library(dir, 6);
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    use_trash_in(dir);
    let roots = ["a", "b"].iter().map(|s| Root { path: dir.join("lib").join(s), reference: false }).collect();
    let opts = ScanOptions { roots, cache_path: None, min_size: 1, modes: Modes::default(), ..Default::default() };
    let r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    let sel = auto_select(&r, &default_rules(), false);
    let plan = build_plan(&r, &sel, action("move", dir), false).unwrap();
    let mut j = Journal::open(&dir.join("journal.db")).unwrap();
    let cancel = AtomicBool::new(false);
    // Cancel after the third file.
    let rep = execute(&plan, &mut j, &cancel, &|done, _| {
        if done == 3 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    })
    .unwrap();
    assert!(rep.cancelled);
    assert_eq!(rep.done, 3);
    drop(j);
    let states = op_states(dir);
    assert_eq!(states.get("done"), Some(&3), "{:?}", states);
    assert_eq!(states.get("pending"), None, "{:?}", states);
}

#[test]
fn trash_reservations_of_skipped_and_cancelled_files_are_released() {
    let t = tempdir();
    let dir = t.path();
    make_library(dir, 8);
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    use_trash_in(dir);
    let roots = ["a", "b"].iter().map(|s| Root { path: dir.join("lib").join(s), reference: false }).collect();
    let opts = ScanOptions { roots, cache_path: None, min_size: 1, modes: Modes::default(), ..Default::default() };
    let r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    let sel = auto_select(&r, &default_rules(), false);
    let plan = build_plan(&r, &sel, Action::Trash, false).unwrap();
    // One file changes after the scan (it must be skipped), and the run is cancelled after the
    // fifth op.
    fs::write(&plan.ops[1].src, b"edited since the scan").unwrap();
    let mut j = Journal::open(&dir.join("journal.db")).unwrap();
    let cancel = AtomicBool::new(false);
    let rep = execute(&plan, &mut j, &cancel, &|done, _| {
        if done == 5 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    })
    .unwrap();
    assert!(rep.cancelled);
    assert_eq!(rep.done, 4);
    assert_eq!(rep.skipped.len(), 1);
    assert_eq!(trash_counts(dir), (4, 4), "a .trashinfo was left for a file that is not in the Trash");
    let u = undo(&mut j, rep.batch_id).unwrap();
    assert_eq!(u.restored, 4);
    assert_eq!(trash_counts(dir), (0, 0));
}
