//! Exports of a scan: CSV (one row per file in a group) and a self-contained HTML report.
use crate::model::{fmt_size, MatchKind, ScanResult};
use crate::rules::{auto_select, choose_keeper, default_rules, Selection};
use crate::saved::SavedReview;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::PathBuf;

/// Write `value` to `path` as compact JSON, streamed (no copy of the whole text in memory).
pub fn write_json<T: serde::Serialize + ?Sized>(value: &T, path: &std::path::Path) -> Result<(), String> {
    use std::io::Write;
    let mut w = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| e.to_string())?);
    serde_json::to_writer(&mut w, value).map_err(|e| e.to_string())?;
    w.flush().map_err(|e| e.to_string())?;
    w.into_inner().map_err(|e| e.to_string())?.sync_all().map_err(|e| e.to_string())
}

pub fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// CSV with one row per file. With a selection, adds whether each file is the keeper or selected.
pub fn to_csv(r: &ScanResult, sel: Option<&Selection>) -> String {
    to_csv_full(r, sel, &HashSet::new())
}

/// The full CSV, which [`from_csv`] reads back: the selection, keepers and excluded groups
/// (by [`crate::saved::group_key`]) ride along, so a review can go through a spreadsheet and back.
pub fn to_csv_full(r: &ScanResult, sel: Option<&Selection>, excluded: &HashSet<usize>) -> String {
    let mut o = String::from("group,kind,score,detector,path,size,mtime_ns,protected,width,height,duration_s,bitrate_kbps,category,checksums");
    if sel.is_some() {
        o.push_str(",keeper,selected,excluded");
    }
    o.push('\n');
    for (gi, g) in r.groups.iter().enumerate() {
        let ex = excluded.contains(&crate::saved::group_key(g));
        for &m in &g.members {
            let f = &r.files[m];
            let _ = write!(
                o,
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                gi + 1,
                match g.kind {
                    MatchKind::Exact => "identical",
                    MatchKind::Similar => "similar",
                },
                g.score,
                csv_field(&g.detector),
                csv_field(&f.path.to_string_lossy()),
                f.size,
                f.mtime_ns,
                f.reference,
                f.media.width.map(|v| v.to_string()).unwrap_or_default(),
                f.media.height.map(|v| v.to_string()).unwrap_or_default(),
                f.media.duration_s.map(|v| format!("{:.1}", v)).unwrap_or_default(),
                f.media.bitrate_kbps.map(|v| v.to_string()).unwrap_or_default(),
                format!("{:?}", f.category).to_lowercase(),
                csv_field(&f.remote_hashes.join(" ")),
            );
            if let Some(s) = sel {
                let _ = write!(o, ",{},{},{}", s.keeper.get(gi) == Some(&m), s.marked.get(m).copied().unwrap_or(false), ex);
            }
            o.push('\n');
        }
    }
    o
}

/// Split CSV text into records (RFC 4180: quoted fields, doubled quotes, newlines in quotes).
pub fn parse_csv(text: &str, sep: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            c if c == sep => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                if !(row.len() == 1 && row[0].is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn truthy(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "yes" | "y" | "1" | "x" | "wahr" | "vrai" | "sí" | "si")
}

/// Read results back from CSV: Deduper's own export, or the same columns from a spreadsheet
/// (only `group`, `path` and `size` are required; `selected`, `keeper` and `excluded` may be
/// edited). Files on this computer are looked up again, so changed or missing files are caught
/// when the review is refreshed. Spreadsheets that save with `;` or tabs are understood.
pub fn from_csv(text: &str, title: &str) -> Result<SavedReview, String> {
    use crate::model::{Category, FileEntry, Group, Root};
    use std::os::unix::fs::MetadataExt;
    let first = text.trim_start_matches('\u{feff}').lines().next().unwrap_or("");
    let sep = [',', ';', '\t'].into_iter().max_by_key(|c| first.matches(*c).count()).unwrap_or(',');
    let rows = parse_csv(text, sep);
    let mut it = rows.into_iter();
    let header: Vec<String> = it.next().ok_or("the file is empty")?.iter().map(|h| h.trim().to_ascii_lowercase()).collect();
    let col = |name: &str| header.iter().position(|h| h == name);
    let (Some(c_group), Some(c_path), Some(c_size)) = (col("group"), col("path"), col("size")) else {
        return Err("this CSV has no group, path and size columns (export one from Deduper to see the layout)".into());
    };
    let get = |row: &Vec<String>, c: Option<usize>| -> String { c.and_then(|i| row.get(i)).map(|s| s.trim().to_string()).unwrap_or_default() };
    let (c_kind, c_score, c_det, c_mtime, c_prot) = (col("kind"), col("score"), col("detector"), col("mtime_ns"), col("protected"));
    let (c_w, c_h, c_dur, c_br, c_cat, c_sum) = (col("width"), col("height"), col("duration_s"), col("bitrate_kbps"), col("category"), col("checksums"));
    let (c_keep, c_sel, c_ex) = (col("keeper"), col("selected"), col("excluded"));

    let mut files: Vec<FileEntry> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    // group label -> (kind, score, detector, members, excluded)
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, (MatchKind, u8, String, Vec<usize>, bool)> = HashMap::new();
    let mut keeper_of: HashMap<String, usize> = HashMap::new();
    let mut marked: HashSet<usize> = HashSet::new();
    for (line, row) in it.enumerate() {
        let path = get(&row, Some(c_path));
        let label = get(&row, Some(c_group));
        if path.is_empty() || label.is_empty() {
            continue;
        }
        let size: u64 = get(&row, Some(c_size)).parse().map_err(|_| format!("line {}: size is not a number", line + 2))?;
        let p = PathBuf::from(&path);
        let cloud = crate::cloud::is_cloud_path(&p);
        if !cloud && !p.is_absolute() {
            return Err(format!("line {}: {} is not a full path", line + 2, path));
        }
        let fi = match index.get(&p) {
            Some(&i) => i,
            None => {
                let md = if cloud { None } else { std::fs::symlink_metadata(&p).ok() };
                let mtime_csv: Option<i64> = get(&row, c_mtime).parse().ok();
                let disk_mtime = md.as_ref().map(|m| m.mtime() * 1_000_000_000 + m.mtime_nsec());
                let cat = match get(&row, c_cat).as_str() {
                    "document" => Category::Document,
                    "ebook" => Category::Ebook,
                    "photo" => Category::Photo,
                    "video" => Category::Video,
                    "music" => Category::Music,
                    "other" => Category::Other,
                    _ => crate::category::by_extension(&crate::category::ext_lower(&p)),
                };
                let mut media = crate::model::MediaInfo::default();
                media.width = get(&row, c_w).parse().ok();
                media.height = get(&row, c_h).parse().ok();
                media.duration_s = get(&row, c_dur).parse().ok();
                media.bitrate_kbps = get(&row, c_br).parse().ok();
                files.push(FileEntry {
                    path: p.clone(),
                    size,
                    dev: md.as_ref().map(|m| m.dev()).unwrap_or(0),
                    // A missing file gets an impossible inode, so the re-check treats it as gone.
                    ino: md.as_ref().map(|m| m.ino()).unwrap_or(0),
                    nlink: md.as_ref().map(|m| m.nlink()).unwrap_or(1),
                    // Without a recorded time, the file as it is now is what was reviewed.
                    mtime_ns: mtime_csv.or(disk_mtime).unwrap_or(0),
                    ctime_ns: md.as_ref().map(|m| m.ctime() * 1_000_000_000 + m.ctime_nsec()).unwrap_or(0),
                    mode: md.as_ref().map(|m| m.mode()).unwrap_or(0o100644),
                    category: cat,
                    reference: truthy(&get(&row, c_prot)),
                    root: 0,
                    media,
                    remote_hashes: get(&row, c_sum).split_whitespace().map(String::from).collect(),
                });
                index.insert(p.clone(), files.len() - 1);
                files.len() - 1
            }
        };
        let e = groups.entry(label.clone()).or_insert_with(|| {
            order.push(label.clone());
            let kind = if get(&row, c_kind).eq_ignore_ascii_case("similar") { MatchKind::Similar } else { MatchKind::Exact };
            let score = get(&row, c_score).parse().unwrap_or(if kind == MatchKind::Exact { 100 } else { 0 });
            let det = Some(get(&row, c_det)).filter(|d| !d.is_empty()).unwrap_or_else(|| "content".into());
            (kind, score, det, Vec::new(), false)
        });
        if !e.3.contains(&fi) {
            e.3.push(fi);
        }
        e.4 |= truthy(&get(&row, c_ex));
        if truthy(&get(&row, c_keep)) && !keeper_of.contains_key(&label) {
            keeper_of.insert(label.clone(), fi);
        }
        if truthy(&get(&row, c_sel)) {
            marked.insert(fi);
        }
    }
    if files.is_empty() {
        return Err("no files found in this CSV".into());
    }
    let n_cloud = files.iter().filter(|f| crate::cloud::is_cloud_path(&f.path)).count();
    if n_cloud > 0 && n_cloud < files.len() {
        return Err("this CSV mixes cloud drive and local files; import them separately".into());
    }
    // Roots: one per cloud drive (its dupes-found goes at the top), or the folder holding every local file.
    let mut roots: Vec<Root> = Vec::new();
    if n_cloud > 0 {
        for f in files.iter_mut() {
            let s = f.path.to_string_lossy().into_owned();
            let name = format!("{}:", s.split_once(':').map(|(n, _)| n).unwrap_or(""));
            let ri = match roots.iter().position(|r| r.path.as_os_str() == name.as_str()) {
                Some(i) => i,
                None => {
                    roots.push(Root { path: PathBuf::from(&name), reference: false });
                    roots.len() - 1
                }
            };
            f.root = ri;
        }
    } else {
        let mut common: PathBuf = files[0].path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        for f in &files {
            while !f.path.starts_with(&common) {
                if !common.pop() {
                    break;
                }
            }
        }
        roots.push(Root { path: common, reference: false });
    }
    let mut r = ScanResult { options_roots: roots, files, ..Default::default() };
    let mut excluded = Vec::new();
    let mut keepers = Vec::new();
    for label in &order {
        let (kind, score, det, members, ex) = groups.remove(label).unwrap();
        if members.len() < 2 {
            continue;
        }
        let n = members.len();
        let g = Group {
            id: r.groups.len(),
            kind,
            score,
            category: r.files[members[0]].category,
            members,
            exact_sets: vec![if kind == MatchKind::Exact { 1 } else { 0 }; n],
            detector: det,
        };
        if ex {
            excluded.push(crate::saved::group_key(&g));
        }
        keepers.push(keeper_of.get(label).copied().filter(|k| g.members.contains(k) && !marked.contains(k)));
        r.groups.push(g);
    }
    if r.groups.is_empty() {
        return Err("no group in this CSV has two or more files".into());
    }
    let any_selection = c_sel.is_some();
    let mut sel = auto_select(&r, &default_rules(), false);
    if any_selection {
        sel.marked = vec![false; r.files.len()];
        for (gi, g) in r.groups.iter().enumerate() {
            if let Some(k) = keepers[gi] {
                sel.keeper[gi] = k;
            } else if g.members.contains(&sel.keeper[gi]) && marked.contains(&sel.keeper[gi]) {
                // The recommended keeper was ticked: keep the best unticked file instead.
                let mut sub = g.clone();
                sub.members.retain(|m| !marked.contains(m));
                if !sub.members.is_empty() {
                    sel.keeper[gi] = choose_keeper(&sub, &r.files, &default_rules());
                }
            }
            let k = sel.keeper[gi];
            for &m in &g.members {
                sel.marked[m] = m != k && marked.contains(&m) && !r.files[m].reference;
            }
        }
    }
    let ex: HashSet<usize> = excluded.iter().copied().collect();
    crate::saved::apply_exclusions(&r, &mut sel, &ex);
    r.stats.files_seen = r.files.len() as u64;
    r.notes.push("Imported from CSV.".into());
    Ok(SavedReview::new(r, sel, excluded, false, Some(title.to_string())))
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A single-file HTML report (no scripts, no external resources), readable in any browser.
pub fn to_html(r: &ScanResult, sel: Option<&Selection>) -> String {
    let mut o = String::new();
    let dupes: usize = r.groups.iter().map(|g| g.members.len() - 1).sum();
    let _ = write!(
        o,
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Deduper report</title><style>
:root{{--fg:#1d1d20;--bg:#fafafa;--card:#fff;--dim:#6b6b73;--line:#e3e3e8;--ok:#1a7f37;--warn:#9a6700;--acc:#3a5bd9}}
@media (prefers-color-scheme:dark){{:root{{--fg:#ececf1;--bg:#18181b;--card:#222226;--dim:#a1a1aa;--line:#33333a;--ok:#57d07a;--warn:#e3b341;--acc:#8ea6ff}}}}
body{{font:15px/1.45 system-ui,sans-serif;color:var(--fg);background:var(--bg);margin:0 auto;padding:24px 16px;max-width:1100px}}
h1{{font-size:1.6em;margin:0}} .sub{{color:var(--dim);margin:4px 0 20px}}
section{{background:var(--card);border:1px solid var(--line);border-radius:10px;margin:0 0 12px;overflow:hidden}}
section h2{{font-size:.95em;margin:0;padding:8px 12px;border-bottom:1px solid var(--line)}}
table{{width:100%;border-collapse:collapse}} td{{padding:5px 12px;border-top:1px solid var(--line);vertical-align:top}}
tr:first-child td{{border-top:0}} td.p{{word-break:break-all}} td.n{{white-space:nowrap;text-align:right;color:var(--dim)}}
.k{{color:var(--ok);font-weight:700}} .r{{color:var(--warn);font-weight:700}} .s{{color:var(--acc);font-weight:700}} .x{{text-decoration:line-through;color:var(--dim)}}
</style></head><body><h1>{} can be freed</h1><p class="sub">{} duplicate files in {} groups · {} files scanned · {}</p>"#,
        fmt_size(r.reclaimable()),
        dupes,
        r.groups.len(),
        r.stats.files_seen,
        esc(&r.options_roots.iter().map(|p| p.path.to_string_lossy().into_owned()).collect::<Vec<_>>().join(", ")),
    );
    if !r.folders.is_empty() {
        let _ = write!(o, "<section><h2>Duplicate folders</h2><table>");
        for fg in &r.folders {
            let dirs: Vec<String> = fg.dirs.iter().map(|d| esc(&d.to_string_lossy())).collect();
            let _ = write!(o, "<tr><td class=\"p\">{}</td><td class=\"n\">{} files · {}</td></tr>", dirs.join("<br>"), fg.files, fmt_size(fg.bytes));
        }
        o.push_str("</table></section>");
    }
    for (gi, g) in r.groups.iter().enumerate() {
        let kind = match g.kind {
            MatchKind::Exact => "Identical".to_string(),
            MatchKind::Similar => format!("<span class=\"s\">Similar ({}%, {})</span>", g.score, esc(&g.detector)),
        };
        let _ = write!(o, "<section><h2>Group {} · {} · {:?}</h2><table>", gi + 1, kind, g.category);
        for &m in &g.members {
            let f = &r.files[m];
            let mut tag = String::new();
            let mut cls = "p";
            if f.reference {
                tag.push_str(" <span class=\"r\">PROTECTED</span>");
            }
            if let Some(s) = sel {
                if s.keeper.get(gi) == Some(&m) {
                    tag.push_str(" <span class=\"k\">KEEP</span>");
                }
                if s.marked.get(m).copied().unwrap_or(false) {
                    cls = "p x";
                }
            }
            let _ = write!(o, "<tr><td class=\"{}\">{}{}</td><td class=\"n\">{}</td></tr>", cls, esc(&f.path.to_string_lossy()), tag, fmt_size(f.size));
        }
        o.push_str("</table></section>");
    }
    o.push_str("<p class=\"sub\">Struck-through files are the ones selected for removal. Generated by Deduper.</p></body></html>\n");
    o
}
