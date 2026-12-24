//! Saved reviews: round trip, exclusions, and re-checking files that changed after saving.
use deduper_core::plan::{build_plan, Action};
use deduper_core::rules::{auto_select, default_rules};
use deduper_core::saved::{self, apply_exclusions, group_key, SavedReview};
use deduper_core::{engine, Root, ScanOptions};
use std::collections::HashSet;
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

#[test]
fn save_exclude_reopen_and_recheck() {
    let t = tempdir();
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
    fs::remove_file(r.files[b_marked[0]].path.to_path_buf()).unwrap();
    let c_keeper = &r.files[sel.keeper[gc]].path.to_path_buf();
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
    let t = tempdir();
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

#[test]
fn csv_round_trip_keeps_selection_keepers_and_exclusions() {
    use deduper_core::report::{from_csv, parse_csv, to_csv_full};
    let t = tempdir();
    // Windows allows no quotes in names.
    let d = t.path().join(if cfg!(windows) { "lib, with commas" } else { "lib, with \"quotes\"" });
    for (i, name) in ["a", "b", "c"].iter().enumerate() {
        write(&d.join(format!("keep/{}.bin", name)), &blob(i as u8, 9_000 + i));
        write(&d.join(format!("copy 1/{}.bin", name)), &blob(i as u8, 9_000 + i));
        write(&d.join(format!("copy 2/{}.bin", name)), &blob(i as u8, 9_000 + i));
    }
    let opts = ScanOptions { roots: vec![Root { path: d.clone(), reference: false }], cache_path: None, min_size: 1, ..Default::default() };
    let r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    let mut sel = auto_select(&r, &default_rules(), false);
    let ex: HashSet<usize> = [group_key(&r.groups[1])].into();
    apply_exclusions(&r, &mut sel, &ex);
    let csv = to_csv_full(&r, Some(&sel), &ex);
    assert_eq!(parse_csv(&csv, ',').len(), 1 + 9);

    let mut back = from_csv(&csv, "test").unwrap();
    assert!(back.refresh().is_clean());
    assert_eq!(back.result.groups.len(), 3);
    let by_path = |rv: &SavedReview| -> Vec<(String, bool)> {
        let mut v: Vec<(String, bool)> =
            rv.result.files.iter().enumerate().map(|(i, f)| (f.path.to_string_lossy().into_owned(), rv.selection.marked[i])).collect();
        v.sort();
        v
    };
    let orig = SavedReview::new(r.clone(), sel.clone(), ex.iter().copied().collect(), false, None);
    assert_eq!(by_path(&back), by_path(&orig));
    let keepers = |rv: &SavedReview| -> Vec<String> {
        let mut v: Vec<String> = rv.selection.keeper.iter().map(|&k| rv.result.files[k].path.to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    assert_eq!(keepers(&back), keepers(&orig));
    assert_eq!(back.excluded.len(), 1);
    build_plan(&back.result, &back.selection, Action::Trash, false).unwrap();

    // Edited in a spreadsheet (semicolons, a ticked keeper, a vanished file): still safe.
    let semi: String = csv
        .lines()
        .map(|l| {
            let f = parse_csv(l, ',').remove(0);
            f.iter()
                .map(|x| if x.contains(';') || x.contains('"') { format!("\"{}\"", x.replace('"', "\"\"")) } else { x.clone() })
                .collect::<Vec<_>>()
                .join(";")
        })
        .collect::<Vec<_>>()
        .join("\r\n")
        .replace(";false;false;false", ";false;true;false");
    let gone = r.files.iter().find(|f| f.path.to_path_buf().ends_with("copy 2/c.bin")).unwrap().path.to_path_buf();
    fs::remove_file(&gone).unwrap();
    let mut ed = from_csv(&semi, "edited").unwrap();
    ed.refresh();
    for (gi, g) in ed.result.groups.iter().enumerate() {
        assert!(!ed.selection.marked[ed.selection.keeper[gi]], "a keeper is never selected");
        assert!(g.members.iter().any(|&m| !ed.selection.marked[m]));
    }
    build_plan(&ed.result, &ed.selection, Action::Trash, false).unwrap();

    // Minimal hand-written CSV.
    let k = d.join("keep/a.bin");
    let c = d.join("copy 1/a.bin");
    let mini =
        format!("group,path,size\n1,\"{}\",9000\n1,\"{}\",9000\n", k.display().to_string().replace('"', "\"\""), c.display().to_string().replace('"', "\"\""));
    let m = from_csv(&mini, "mini").unwrap();
    assert_eq!(m.result.groups.len(), 1);
    assert_eq!(m.selection.marked_count(), 1);
    assert!(from_csv("name,size\nx,1\n", "bad").is_err());
}

#[test]
fn the_saved_list_reads_the_summary_and_still_lists_older_files() {
    let t = tempdir();
    let d = t.path().join("lib");
    for i in 0..3u8 {
        write(&d.join(format!("a/{}.bin", i)), &blob(i, 30_000));
        write(&d.join(format!("b/{}.bin", i)), &blob(i, 30_000));
    }
    let opts = ScanOptions { roots: vec![Root { path: d.clone(), reference: false }], cache_path: None, min_size: 1, ..Default::default() };
    let r = engine::scan(&opts, &AtomicBool::new(false), &|_| {});
    let mut sel = auto_select(&r, &default_rules(), false);
    let first = r.groups[0].members.iter().copied().find(|&m| sel.marked[m]).unwrap();
    sel.marked[first] = false;
    let rev = SavedReview::new(r.clone(), sel.clone(), vec![], false, Some("new".into()));
    let dir = t.path().join("saved");
    rev.save(&dir.join("new.json")).unwrap();

    // As written before summaries existed: the same review without one.
    let mut old: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("new.json")).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("summary");
    old["title"] = "old".into();
    old["saved_at"] = (rev.saved_at - 10).into();
    fs::write(dir.join("old.json"), serde_json::to_string(&old).unwrap()).unwrap();

    let list = saved::list_in(&dir);
    assert_eq!(list.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["new", "old"]);
    for info in &list {
        assert_eq!(info.groups, 3);
        assert_eq!(info.selected, 2, "{}", info.title);
        assert_eq!(info.selected_bytes, 60_000);
        assert_eq!(info.reclaimable, r.reclaimable());
    }
    // The summary is only for the list: the review opens as saved.
    let back = saved::load(&dir.join("new.json")).unwrap();
    assert_eq!(back.selection.marked, sel.marked);
    assert_eq!(back.title, "new");
}
