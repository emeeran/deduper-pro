//! Keeper rules: decide which file in a group survives. Evaluated in order; first rule that
//! distinguishes the candidates wins; alphabetical path is the final deterministic tie-break.
use crate::model::{FileEntry, Group, MatchKind, ScanResult};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", content = "value", rename_all = "snake_case")]
pub enum Rule {
    /// Prefer files under this path.
    PreferPath(String),
    /// Avoid keeping files under this path.
    AvoidPath(String),
    /// Largest resolution, lossless over lossy, higher bitrate.
    HighestQuality,
    /// Most metadata fields (EXIF, tags, OPF).
    RichestMetadata,
    Oldest,
    Newest,
    ShortestPath,
    NoCopyMarkers,
    Largest,
}

impl Rule {
    pub fn label(&self) -> String {
        match self {
            Rule::PreferPath(p) => format!("Prefer files in {}", p),
            Rule::AvoidPath(p) => format!("Avoid keeping files in {}", p),
            Rule::HighestQuality => "Highest quality".into(),
            Rule::RichestMetadata => "Richest metadata".into(),
            Rule::Oldest => "Oldest".into(),
            Rule::Newest => "Newest".into(),
            Rule::ShortestPath => "Shortest path".into(),
            Rule::NoCopyMarkers => "Name without \"copy\" markers".into(),
            Rule::Largest => "Largest file".into(),
        }
    }
}

pub fn default_rules() -> Vec<Rule> {
    let mut v = Vec::new();
    if let Some(h) = crate::paths::home() {
        for d in ["Downloads", ".cache"] {
            v.push(Rule::AvoidPath(h.join(d).to_string_lossy().into_owned()));
        }
    }
    v.push(Rule::AvoidPath("/tmp".into()));
    v.extend([Rule::HighestQuality, Rule::RichestMetadata, Rule::Oldest, Rule::ShortestPath, Rule::NoCopyMarkers]);
    v
}

pub fn has_copy_marker(path: &Path) -> bool {
    let name = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let markers = ["copy of", " - copy", "_copy", "(copy", " copy", "kopie", "副本"];
    if markers.iter().any(|m| name.contains(m)) {
        return true;
    }
    // "name (1)", "name(2)", "name_1" style suffixes.
    let t = name.trim_end();
    if t.ends_with(')') {
        if let Some(open) = t.rfind('(') {
            return t[open + 1..t.len() - 1].chars().all(|c| c.is_ascii_digit()) && open + 1 < t.len() - 1;
        }
    }
    false
}

fn score(rule: &Rule, f: &FileEntry) -> i128 {
    match rule {
        Rule::PreferPath(p) => f.path.starts_with(p) as i128,
        Rule::AvoidPath(p) => -(f.path.starts_with(p) as i128),
        Rule::HighestQuality => {
            let px = f.media.width.unwrap_or(0) as i128 * f.media.height.unwrap_or(0) as i128;
            let lossless = f.media.lossless.unwrap_or(false) as i128;
            let br = f.media.bitrate_kbps.unwrap_or(0) as i128;
            (px << 24) + (lossless << 20) + br
        }
        Rule::RichestMetadata => f.media.metadata_fields as i128,
        Rule::Oldest => -(f.mtime_ns as i128),
        Rule::Newest => f.mtime_ns as i128,
        Rule::ShortestPath => -(f.path.components().count() as i128 * 10_000 + f.path.as_os_str().len() as i128),
        Rule::NoCopyMarkers => -(has_copy_marker(&f.path) as i128),
        Rule::Largest => f.size as i128,
    }
}

/// Pick the keeper of a group. Reference files always win.
pub fn choose_keeper(g: &Group, files: &[FileEntry], rules: &[Rule]) -> usize {
    let mut cands: Vec<usize> = g.members.clone();
    let refs: Vec<usize> = cands.iter().copied().filter(|&m| files[m].reference).collect();
    if !refs.is_empty() {
        cands = refs;
    }
    for r in rules {
        if cands.len() == 1 {
            break;
        }
        // Quality only means something when content differs.
        if *r == Rule::HighestQuality && g.kind == MatchKind::Exact {
            continue;
        }
        let best = cands.iter().map(|&m| score(r, &files[m])).max().unwrap();
        cands.retain(|&m| score(r, &files[m]) == best);
    }
    *cands.iter().min_by(|&&a, &&b| files[a].path.cmp(&files[b].path)).unwrap()
}

/// Selection state: which files are marked for action and which file is each group's keeper.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Selection {
    pub marked: Vec<bool>,
    pub keeper: Vec<usize>,
}

impl Selection {
    pub fn empty(r: &ScanResult) -> Self {
        Selection { marked: vec![false; r.files.len()], keeper: r.groups.iter().map(|g| g.members[0]).collect() }
    }
    pub fn marked_count(&self) -> usize {
        self.marked.iter().filter(|m| **m).count()
    }
    pub fn marked_bytes(&self, r: &ScanResult) -> u64 {
        self.marked.iter().enumerate().filter(|(_, m)| **m).map(|(i, _)| r.files[i].size).sum()
    }
}

/// Mark every non-keeper (skipping reference files and hardlinks of the keeper).
/// Similar groups are only marked when `include_similar` is set.
pub fn auto_select(r: &ScanResult, rules: &[Rule], include_similar: bool) -> Selection {
    let mut sel = Selection::empty(r);
    for (gi, g) in r.groups.iter().enumerate() {
        let k = choose_keeper(g, &r.files, rules);
        sel.keeper[gi] = k;
        if g.kind == MatchKind::Similar && !include_similar {
            continue;
        }
        mark_group(r, &mut sel, gi);
    }
    sel
}

pub fn mark_group(r: &ScanResult, sel: &mut Selection, gi: usize) {
    let g = &r.groups[gi];
    let k = sel.keeper[gi];
    let kf = &r.files[k];
    for &m in &g.members {
        let f = &r.files[m];
        sel.marked[m] = m != k && !f.reference && !(f.dev == kf.dev && f.ino == kf.ino);
    }
}

pub fn set_keeper(r: &ScanResult, sel: &mut Selection, gi: usize, file: usize, remark: bool) {
    sel.keeper[gi] = file;
    sel.marked[file] = false;
    if remark {
        mark_group(r, sel, gi);
    }
}
