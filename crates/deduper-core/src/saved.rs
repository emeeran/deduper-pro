//! Saved reviews: a scan result together with the selection, keepers and excluded groups, so a
//! review can be finished (and acted on) later. Stored as JSON in
//! `~/.local/share/deduper/saved/`, or anywhere the user chooses.
//!
//! Opening a saved review re-checks every local file against the disk: files that are gone are
//! dropped from their groups, changed files are unmarked, and a group whose keeper changed is
//! excluded, so nothing acts on stale facts. (Execution re-checks each file again anyway.)
use crate::model::{Group, ScanResult};
use crate::rules::{auto_select, default_rules, Selection};
use crate::sys::MetaExt;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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

/// What the saved list shows of a review, written into the file when it is saved so listing
/// does not have to load every result.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Summary {
    pub groups: usize,
    pub selected: usize,
    pub selected_bytes: u64,
    pub reclaimable: u64,
}

impl Summary {
    fn of(result: &ScanResult, selection: &Selection) -> Summary {
        Summary {
            groups: result.groups.len(),
            selected: selection.marked_count(),
            selected_bytes: selection.marked_bytes(result),
            reclaimable: result.reclaimable(),
        }
    }
}

/// A review as written to disk, borrowing its parts, so the app can save the results it shows
/// without copying them: `SavedReview`'s fields, plus a `Summary` ahead of the results for the
/// saved list.
#[derive(Serialize)]
pub struct ReviewRef<'a> {
    format: &'static str,
    version: u32,
    saved_at: i64,
    title: &'a str,
    summary: Summary,
    result: &'a ScanResult,
    selection: &'a Selection,
    excluded: &'a [usize],
    include_similar: bool,
}

impl<'a> ReviewRef<'a> {
    /// A review saved now.
    pub fn new(result: &'a ScanResult, selection: &'a Selection, excluded: &'a [usize], include_similar: bool, title: &'a str) -> Self {
        let summary = Summary::of(result, selection);
        ReviewRef { format: FORMAT, version: 1, saved_at: now(), title, summary, result, selection, excluded, include_similar }
    }

    /// Write atomically (temp file, then rename).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        crate::report::write_json(self, &tmp)?;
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
}

/// The fields of a saved file read for the saved list; the rest is skipped, not built.
#[derive(Default, Deserialize)]
struct Head {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    saved_at: i64,
    #[serde(default)]
    summary: Option<Summary>,
}

/// Read a saved file's fields up to its summary, then stop: `Written` puts the summary ahead of
/// the results, so the saved list reads a few hundred bytes of each file. Files without one are
/// read to the end.
fn read_head(path: &Path) -> Option<Head> {
    use serde::de::{Error, IgnoredAny, MapAccess, Visitor};
    struct Fields<'a>(&'a mut Head);
    impl<'de> Visitor<'de> for Fields<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a saved review")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<(), A::Error> {
            while let Some(key) = m.next_key::<String>()? {
                match key.as_str() {
                    "format" => self.0.format = m.next_value()?,
                    "title" => self.0.title = m.next_value()?,
                    "saved_at" => self.0.saved_at = m.next_value()?,
                    "summary" => self.0.summary = m.next_value()?,
                    // Everything the list needs is in hand: leave the rest unread.
                    _ if self.0.summary.is_some() => return Err(A::Error::custom("stopped after the summary")),
                    _ => {
                        m.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(())
        }
    }
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut head = Head::default();
    // Stopping early ends in an error by design; what was read is in `head` either way.
    let _ = serde::Deserializer::deserialize_map(&mut serde_json::Deserializer::from_reader(file), Fields(&mut head));
    Some(head)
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

    /// This review as written to disk.
    pub fn borrowed(&self) -> ReviewRef<'_> {
        ReviewRef {
            format: FORMAT,
            version: self.version,
            saved_at: self.saved_at,
            title: &self.title,
            summary: self.summary(),
            result: &self.result,
            selection: &self.selection,
            excluded: &self.excluded,
            include_similar: self.include_similar,
        }
    }

    /// Write atomically (temp file, then rename).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.borrowed().save(path)
    }

    /// Save into the saved folder under a new timestamped name; returns the path.
    pub fn save_new(&self) -> Result<PathBuf, String> {
        self.borrowed().save_new()
    }

    pub fn summary(&self) -> Summary {
        Summary::of(&self.result, &self.selection)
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
        // (gone, changed) of one file.
        let look = |i: usize| {
            let f = &r.files[i];
            let path = f.path.to_path_buf();
            if crate::cloud::is_cloud_path(&path) {
                return (false, false);
            }
            match std::fs::symlink_metadata(&path) {
                Ok(md) if md.file_type().is_file() => (false, md.len() != f.size || md.mtime_ns() != f.mtime_ns || crate::sys::file_id(&md, &path).1 != f.ino),
                _ => (true, false),
            }
        };
        // Several at a time: on a network share each look waits about 10 ms for the server, which
        // adds up to minutes for a large review. The threads wait, they do not compute.
        let mut todo: Vec<usize> = in_group.into_iter().collect();
        todo.sort_unstable();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let seen: Vec<(usize, (bool, bool))> = std::thread::scope(|s| {
            let work = || {
                let mut out = Vec::new();
                while let Some(&i) = todo.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    out.push((i, look(i)));
                }
                out
            };
            let threads: Vec<_> = (0..todo.len().min(16)).map(|_| s.spawn(work)).collect();
            threads.into_iter().flat_map(|t| t.join().expect("checking a saved file")).collect()
        });
        for (i, (g, c)) in seen {
            gone[i] = g;
            changed[i] = c;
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
    // Look at the format first without building the whole document: a large result as a JSON
    // tree takes several times the memory of the result itself.
    let head: Head = serde_json::from_str(&txt).map_err(|e| format!("not a Deduper file: {}", e))?;
    if head.format.as_deref() == Some(FORMAT) {
        let mut rev: SavedReview = serde_json::from_str(&txt).map_err(|e| format!("damaged saved review: {}", e))?;
        rev.result.share_folders();
        let ok = rev.selection.marked.len() == rev.result.files.len() && rev.selection.keeper.len() == rev.result.groups.len();
        if !ok {
            return Err("damaged saved review: the selection does not match the results".into());
        }
        return Ok(rev);
    }
    let mut r: ScanResult = serde_json::from_str(&txt).map_err(|e| format!("not a Deduper results file: {}", e))?;
    r.share_folders();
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
    saved_dir().map(|d| list_in(&d)).unwrap_or_default()
}

/// Saved reviews in `dir`, newest first.
pub fn list_in(dir: &Path) -> Vec<SavedInfo> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<SavedInfo> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let head = read_head(&p)?;
            let (title, saved_at, sum) = match head.summary {
                Some(sum) if head.format.as_deref() == Some(FORMAT) => (head.title, head.saved_at, sum),
                // Saved before summaries were written, or plain results: load them in full.
                _ => {
                    let rev = load(&p).ok()?;
                    let sum = rev.summary();
                    (rev.title, rev.saved_at, sum)
                }
            };
            Some(SavedInfo {
                title,
                saved_at,
                groups: sum.groups,
                selected: sum.selected,
                selected_bytes: sum.selected_bytes,
                reclaimable: sum.reclaimable,
                path: p,
            })
        })
        .collect();
    out.sort_by_key(|i| std::cmp::Reverse(i.saved_at));
    out
}
