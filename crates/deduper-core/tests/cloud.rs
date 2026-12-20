//! Cloud drive scans and clean-up through rclone, against a local-type rclone remote (the same
//! code path as Google Drive or OneDrive, minus the network). Skipped when rclone is missing.
use deduper_core::exec::{execute, undo, Journal};
use deduper_core::plan::{build_plan, Action};
use deduper_core::rules::{auto_select, default_rules};
use deduper_core::{cloud, engine, Root, ScanOptions, ScanResult};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Once;

fn setup() -> Option<tempfile::TempDir> {
    if !cloud::available() {
        eprintln!("rclone not installed; skipping");
        return None;
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("deduper-cloud-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("rclone.conf");
        fs::write(&conf, "[testdrive]\ntype = local\n").unwrap();
        std::env::set_var("RCLONE_CONFIG", &conf);
    });
    Some(tempfile::tempdir().unwrap())
}

fn write(p: &Path, data: &[u8]) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn blob(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

fn remote(p: &Path) -> PathBuf {
    PathBuf::from(format!("testdrive:{}", p.display()))
}

fn scan(roots: Vec<Root>) -> ScanResult {
    let opts = ScanOptions { roots, cache_path: None, min_size: 1, ..Default::default() };
    engine::scan(&opts, &AtomicBool::new(false), &|_| {})
}

#[test]
fn lists_the_configured_drives() {
    let Some(_t) = setup() else { return };
    let r = cloud::remotes().unwrap();
    assert!(r.iter().any(|x| x.name == "testdrive" && x.kind == "local"), "{:?}", r);
}

#[test]
fn finds_copies_by_checksum_moves_them_on_the_drive_and_undoes() {
    let Some(t) = setup() else { return };
    let d = t.path();
    write(&d.join("Photos/beach.jpg"), &blob(1, 40_000));
    write(&d.join("Backup/beach (1).jpg"), &blob(1, 40_000));
    write(&d.join("Backup/old/beach.jpg"), &blob(1, 40_000));
    write(&d.join("Backup/other.jpg"), &blob(2, 40_000)); // same size, other content
    write(&d.join("notes.txt"), &blob(3, 900));
    let r = scan(vec![Root { path: remote(d), reference: false }]);
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert!(cloud::is_cloud_result(&r));
    assert_eq!(r.groups.len(), 1, "{:?}", r.groups);
    assert_eq!(r.groups[0].members.len(), 3);
    assert!(r.notes.iter().any(|n| n.contains("md5")), "{:?}", r.notes);
    let sel = auto_select(&r, &default_rules(), false);
    let keeper = r.files[sel.keeper[0]].path.to_path_buf();
    assert!(keeper.to_string_lossy().ends_with("Photos/beach.jpg"), "{}", keeper.display());

    // Only moves are allowed on a drive.
    assert!(build_plan(&r, &sel, Action::Trash, false).is_err());
    let plan = build_plan(&r, &sel, Action::MoveTo(PathBuf::from("/unused")), false).unwrap();
    assert_eq!(plan.ops.len(), 2);
    let jt = tempfile::tempdir().unwrap();
    let mut j = Journal::open(&jt.path().join("j.db")).unwrap();
    let rep = execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).unwrap();
    assert_eq!(rep.done, 2, "{:?} {:?}", rep.skipped, rep.failed);
    assert!(d.join("Photos/beach.jpg").is_file());
    assert!(!d.join("Backup/beach (1).jpg").exists());
    let batch = d.join("dupes-found").join(&plan.batch);
    assert!(batch.join("Backup/beach (1).jpg").is_file());
    assert!(batch.join("Backup/old/beach.jpg").is_file());
    assert!(fs::read_to_string(batch.join("MANIFEST.jsonl")).unwrap().lines().count() == 2);
    assert_eq!(j.batches(1)[0].action, "cloud-move");

    // A rescan ignores dupes-found.
    assert!(scan(vec![Root { path: remote(d), reference: false }]).groups.is_empty());

    let u = undo(&mut j, rep.batch_id).unwrap();
    assert_eq!(u.restored, 2, "{:?}", u.skipped);
    assert_eq!(fs::read(d.join("Backup/beach (1).jpg")).unwrap(), blob(1, 40_000));
    assert!(d.join("Backup/old/beach.jpg").is_file());
    assert!(!batch.exists(), "the empty batch folder is tidied away");
}

#[test]
fn skips_files_that_changed_and_keeps_protected_folders() {
    let Some(t) = setup() else { return };
    let d = t.path();
    write(&d.join("main/song.flac"), &blob(5, 30_000));
    write(&d.join("inbox/song.flac"), &blob(5, 30_000));
    write(&d.join("inbox/song (2).flac"), &blob(5, 30_000));
    let r = scan(vec![Root { path: remote(&d.join("main")), reference: true }, Root { path: remote(&d.join("inbox")), reference: false }]);
    assert_eq!(r.groups.len(), 1);
    let mut sel = auto_select(&r, &default_rules(), false);
    let keeper = sel.keeper[0];
    assert!(r.files[keeper].reference, "the protected copy is kept");
    // Marking the protected file is refused.
    let mut bad = sel.clone();
    bad.marked[keeper] = true;
    bad.keeper[0] = r.groups[0].members.iter().copied().find(|&m| m != keeper).unwrap();
    bad.marked[bad.keeper[0]] = false;
    assert!(build_plan(&r, &bad, Action::MoveTo("/x".into()), false).is_err());

    let plan = build_plan(&r, &sel, Action::MoveTo("/x".into()), false).unwrap();
    assert_eq!(plan.ops.len(), 2);
    // One copy changes after the scan: it must stay.
    write(&d.join("inbox/song (2).flac"), &blob(6, 30_000));
    let jt = tempfile::tempdir().unwrap();
    let mut j = Journal::open(&jt.path().join("j.db")).unwrap();
    let rep = execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).unwrap();
    assert_eq!(rep.done, 1);
    assert_eq!(rep.skipped.len(), 1);
    assert!(d.join("inbox/song (2).flac").is_file());
    assert!(d.join("main/song.flac").is_file());

    // Emptying deletes only while the keeper is intact.
    let moved = d.join("inbox/dupes-found").join(&plan.batch).join("song.flac");
    assert!(moved.is_file());
    let (n, _, kept) = j.empty_batch(rep.batch_id).unwrap();
    assert_eq!((n, kept.len()), (1, 0));
    assert!(!moved.exists());
    assert!(!d.join("inbox/dupes-found").join(&plan.batch).exists());
    sel.marked.iter_mut().for_each(|m| *m = false);
}

#[test]
fn refuses_to_mix_cloud_and_local_folders() {
    let Some(t) = setup() else { return };
    let r = scan(vec![Root { path: remote(t.path()), reference: false }, Root { path: t.path().to_path_buf(), reference: false }]);
    assert!(r.groups.is_empty());
    assert!(r.errors.iter().any(|(_, e)| e.contains("can't be scanned together")));
}

#[test]
fn unknown_drive_is_an_error() {
    let Some(_t) = setup() else { return };
    let r = scan(vec![Root { path: PathBuf::from("nosuchdrive:Photos"), reference: false }]);
    assert!(r.errors.iter().any(|(_, e)| e.contains("no cloud drive called")), "{:?}", r.errors);
}
