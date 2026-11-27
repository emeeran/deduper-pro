//! Saved reviews: a scan result together with the selection, keepers and excluded groups, so a
//! review can be finished (and acted on) later. Stored as JSON in
//! `~/.local/share/deduper/saved/`, or anywhere the user chooses.
//!
//! Opening a saved review re-checks every local file against the disk: files that are gone are
//! dropped from their groups, changed files are unmarked, and a group whose keeper changed is
//! excluded, so nothing acts on stale facts. (Execution re-checks each file again anyway.)
use crate::model::{Group, ScanResult};
use crate::rules::{auto_select, default_rules, Selection};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const FORMAT: &str = "deduper-review";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedReview {
    pub format: String,
    pub version: u32,
    /// Unix seconds.
    pub saved_at: i64,
    pub title: String,
    pub result: ScanResult,
    pub selection: Selection,
    /// Groups left out of selection, by [`group_key`].
    #[serde(default)]
    pub excluded: Vec<usize>,
    #[serde(default)]
    pub include_similar: bool,
}

/// What opening a review found on disk.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Freshness {
    /// Files no longer there (dropped from their groups).
    pub gone: usize,
    /// Files that changed since the scan (unmarked).
    pub changed: usize,
    /// Groups that fell below two files and were removed.
    pub groups_dropped: usize,
    /// Groups excluded because their keeper changed or vanished.
    pub groups_excluded: usize,
}

impl Freshness {
    pub fn is_clean(&self) -> bool {
        *self == Freshness::default()
    }
}

/// Stable identity of a group within one result: its lowest file index. File indices never
/// change after a scan, and an excluded group is never acted on, so the key survives clean-ups.
pub fn group_key(g: &Group) -> usize {
    g.members.iter().copied().min().unwrap_or(usize::MAX)
}

/// Unmark every file in the excluded groups.
pub fn apply_exclusions(r: &ScanResult, sel: &mut Selection, excluded: &HashSet<usize>) {
    for g in &r.groups {
        if excluded.contains(&group_key(g)) {
            for &m in &g.members {
                sel.marked[m] = false;
            }
        }
    }
}

pub fn saved_dir() -> Option<PathBuf> {
    crate::paths::data_home().map(|d| d.join("deduper").join("saved"))
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// A short title from the scanned folders' names.
pub fn default_title(r: &ScanResult) -> String {
    let names: Vec<String> = r
        .options_roots
        .iter()
        .filter(|x| !x.reference)
        .map(|x| x.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| x.path.to_string_lossy().into_owned()))
        .collect();
    match names.len() {
        0 => "Duplicates".into(),
        1..=3 => names.join(", "),
        n => format!("{} and {} more", names[..2].join(", "), n - 2),
    }
}

impl SavedReview {
    pub fn new(result: ScanResult, selection: Selection, excluded: Vec<usize>, include_similar: bool, title: Option<String>) -> SavedReview {
        let title = title.unwrap_or_else(|| default_title(&result));
        SavedReview { format: FORMAT.into(), version: 1, saved_at: now(), title, result, selection, excluded, include_similar }
    }

    /// Write atomically (temp file, then rename).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        let txt = serde_json::to_string(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, txt).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    /// Save into the saved folder under a new timestamped name; returns the path.
    pub fn save_new(&self) -> Result<PathBuf, String> {
        let dir = saved_dir().ok_or("HOME is not set")?;
        let base = crate::plan::batch_name();
        let mut p = dir.join(format!("{}.json", base));
        let mut i = 2;
        while p.exists() {
            p = dir.join(format!("{}-{}.json", base, i));
            i += 1;
        }
        self.save(&p)?;
        Ok(p)
    }

    /// Bytes the current selection would free.
    pub fn selected_bytes(&self) -> u64 {
        self.selection.marked_bytes(&self.result)
    }

    /// Re-check local files against the disk (cloud files are re-checked when acted on).
    pub fn refresh(&mut self) -> Freshness {
        let mut fr = Freshness::default();
        let r = &self.result;
        let mut gone = vec![false; r.files.len()];
        let mut changed = vec![false; r.files.len()];
        let in_group: HashSet<usize> = r.groups.iter().flat_map(|g| g.members.iter().copied()).collect();
        for &i in &in_group {
            let f = &r.files[i];
            if crate::cloud::is_cloud_path(&f.path) {
                continue;
            }
            match std::fs::symlink_metadata(&f.path) {
                Err(_) => gone[i] = true,
                Ok(md) if !md.file_type().is_file() => gone[i] = true,
                Ok(md) => {
                    let mtime = md.mtime() * 1_000_000_000 + md.mtime_nsec();
                    if md.len() != f.size || mtime != f.mtime_ns || md.ino() != f.ino {
                        changed[i] = true;
                    }
                }
            }
        }
        fr.gone = gone.iter().filter(|x| **x).count();
        fr.changed = changed.iter().filter(|x| **x).count();
        if fr.gone == 0 && fr.changed == 0 {
            return fr;
        }
        let mut excluded: HashSet<usize> = self.excluded.iter().copied().collect();
        let mut groups = Vec::new();
        let mut keepers = Vec::new();
        for (gi, g) in self.result.groups.iter().enumerate() {
            let keeper = self.selection.keeper.get(gi).copied().unwrap_or(g.members[0]);
            let key_before = group_key(g);
            let mut ng = g.clone();
            let keep: Vec<bool> = g.members.iter().map(|&m| !gone[m]).collect();
            ng.members = g.members.iter().zip(&keep).filter(|(_, k)| **k).map(|(m, _)| *m).collect();
            ng.exact_sets = g.exact_sets.iter().zip(&keep).filter(|(_, k)| **k).map(|(s, _)| *s).collect();
            if ng.members.len() < 2 {
                fr.groups_dropped += 1;
                continue;
            }
            let was_excluded = excluded.remove(&key_before);
            let mut exclude = was_excluded;
            let mut k = keeper;
            if gone[keeper] || changed[keeper] {
                // The copy meant to stay is not what was reviewed: leave this group alone.
                if !was_excluded {
                    fr.groups_excluded += 1;
                }
                exclude = true;
                if gone[keeper] {
                    k = ng.members[0];
                }
            }
            if exclude {
                excluded.insert(group_key(&ng));
            }
            keepers.push(k);
            groups.push(ng);
        }
        for (i, g) in groups.iter_mut().enumerate() {
            g.id = i;
        }
        for i in 0..self.selection.marked.len() {
            if gone[i] || changed[i] {
                self.selection.marked[i] = false;
            }
        }
        self.result.groups = groups;
        self.selection.keeper = keepers;
        let live: HashSet<usize> = self.result.groups.iter().map(group_key).collect();
        excluded.retain(|k| live.contains(k));
        self.excluded = excluded.into_iter().collect();
        self.excluded.sort();
        let ex: HashSet<usize> = self.excluded.iter().copied().collect();
        apply_exclusions(&self.result, &mut self.selection, &ex);
        fr
    }
}

/// Read a saved review, or a plain scan report (`deduper scan --json`), which gets the
/// recommended selection.
pub fn load(path: &Path) -> Result<SavedReview, String> {
    let txt = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let is_csv =
        path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv")) || txt.trim_start_matches('\u{feff}').to_ascii_lowercase().starts_with("group");
    if is_csv {
        let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Imported".into());
        return crate::report::from_csv(&txt, &title);
    }
    let v: serde_json::Value = serde_json::from_str(&txt).map_err(|e| format!("not a Deduper file: {}", e))?;
    if v.get("format").and_then(|f| f.as_str()) == Some(FORMAT) {
        let rev: SavedReview = serde_json::from_value(v).map_err(|e| format!("damaged saved review: {}", e))?;
        let ok = rev.selection.marked.len() == rev.result.files.len() && rev.selection.keeper.len() == rev.result.groups.len();
        if !ok {
            return Err("damaged saved review: the selection does not match the results".into());
        }
        return Ok(rev);
    }
    let r: ScanResult = serde_json::from_value(v).map_err(|e| format!("not a Deduper results file: {}", e))?;
    let sel = auto_select(&r, &default_rules(), false);
    let saved_at =
        std::fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
    let mut rev = SavedReview::new(r, sel, vec![], false, None);
    rev.saved_at = saved_at.unwrap_or(rev.saved_at);
    Ok(rev)
}

/// One row of the saved list.
#[derive(Debug, Clone)]
pub struct SavedInfo {
    pub path: PathBuf,
    pub title: String,
    pub saved_at: i64,
    pub groups: usize,
    pub selected: usize,
    pub selected_bytes: u64,
    pub reclaimable: u64,
}

/// Saved reviews in the saved folder, newest first.
pub fn list() -> Vec<SavedInfo> {
    let Some(dir) = saved_dir() else { return vec![] };
    let Ok(rd) = std::fs::read_dir(&dir) else { return vec![] };
    let mut out: Vec<SavedInfo> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let rev = load(&p).ok()?;
            Some(SavedInfo {
                title: rev.title.clone(),
                saved_at: rev.saved_at,
                groups: rev.result.groups.len(),
                selected: rev.selection.marked_count(),
                selected_bytes: rev.selected_bytes(),
                reclaimable: rev.result.reclaimable(),
                path: p,
            })
        })
        .collect();
    out.sort_by_key(|i| std::cmp::Reverse(i.saved_at));
    out
}
