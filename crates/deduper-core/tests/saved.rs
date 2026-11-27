//! Saved reviews: round trip, exclusions, and re-checking files that changed after saving.
use deduper_core::plan::{build_plan, Action};
use deduper_core::rules::{auto_select, default_rules};
use deduper_core::saved::{self, apply_exclusions, group_key, SavedReview};
use deduper_core::{engine, Root, ScanOptions};
use std::collections::HashSet;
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

#[test]
fn save_exclude_reopen_and_recheck() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("lib");
    for (i, name) in ["a", "b", "c"].iter().enumerate() {
        write(&d.join(format!("keep/{}.bin", name)), &blob(i as u8, 20_000 + i));
        write(&d.join(format!("copy1/{}.bin", name)), &blob(i as u8, 20_000 + i));
        write(&d.join(format!("copy2/{}.bin", name)), &blob(i as u8, 20_000 + i));
    }
    let opts = ScanOptions { roots: vec![Root { path: d.clone(), reference: false }], cache_path: None, min_size: 1, ..Default::default() };
    let r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    assert_eq!(r.groups.len(), 3);
    let mut sel = auto_select(&r, &default_rules(), false);
    assert_eq!(sel.marked_count(), 6);

    // Exclude the group of a.bin.
    let ga = r.groups.iter().position(|g| r.files[g.members[0]].path.ends_with("a.bin")).unwrap();
    let excluded: HashSet<usize> = [group_key(&r.groups[ga])].into();
    apply_exclusions(&r, &mut sel, &excluded);
    assert_eq!(sel.marked_count(), 4);
    let plan = build_plan(&r, &sel, Action::Trash, false).unwrap();
    assert!(plan.ops.iter().all(|o| !o.src.ends_with("a.bin")), "excluded groups are never acted on");

    let rev = SavedReview::new(r.clone(), sel.clone(), excluded.iter().copied().collect(), false, None);
    assert_eq!(rev.title, "lib");
    let path = t.path().join("saved/review.json");
    rev.save(&path).unwrap();

    // Untouched: opens exactly as saved.
    let mut back = saved::load(&path).unwrap();
    assert!(back.refresh().is_clean());
    assert_eq!(back.selection.marked, sel.marked);
    assert_eq!(back.excluded, vec![group_key(&r.groups[ga])]);

    // After saving: one copy of b is deleted, the keeper of c is edited.
    let gb = r.groups.iter().position(|g| r.files[g.members[0]].path.ends_with("b.bin")).unwrap();
    let gc = r.groups.iter().position(|g| r.files[g.members[0]].path.ends_with("c.bin")).unwrap();
    let b_marked: Vec<usize> = r.groups[gb].members.iter().copied().filter(|&m| sel.marked[m]).collect();
    fs::remove_file(&r.files[b_marked[0]].path).unwrap();
    let c_keeper = &r.files[sel.keeper[gc]].path;
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(c_keeper, &blob(99, 20_002));

    let mut back = saved::load(&path).unwrap();
    let fr = back.refresh();
    assert_eq!((fr.gone, fr.changed, fr.groups_excluded, fr.groups_dropped), (1, 1, 1, 0), "{:?}", fr);
    assert_eq!(back.result.groups.len(), 3);
    let nb = back.result.groups.iter().find(|g| back.result.files[g.members[0]].path.ends_with("b.bin")).unwrap();
    assert_eq!(nb.members.len(), 2, "the deleted copy left its group");
    assert_eq!(nb.exact_sets.len(), 2);
    // a stays excluded, c is now excluded too; only the remaining copy of b is selected.
    assert_eq!(back.excluded.len(), 2);
    assert_eq!(back.selection.marked_count(), 1);
    assert_eq!(back.selection.keeper.len(), back.result.groups.len());
    build_plan(&back.result, &back.selection, Action::Trash, false).unwrap();
}

#[test]
fn opens_a_plain_scan_report() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(&d.join("x/1.bin"), &blob(1, 5000));
    write(&d.join("y/1.bin"), &blob(1, 5000));
    let opts = ScanOptions { roots: vec![Root { path: d.to_path_buf(), reference: false }], cache_path: None, min_size: 1, ..Default::default() };
    let r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    let p = d.join("report.json");
    fs::write(&p, serde_json::to_string(&r).unwrap()).unwrap();
    let rev = saved::load(&p).unwrap();
    assert_eq!(rev.selection.marked_count(), 1, "a plain report gets the recommended selection");
    assert!(saved::load(&d.join("x/1.bin")).is_err());
}
