//! Exports of a scan: CSV (one row per file in a group) and a self-contained HTML report.
use crate::model::{fmt_size, MatchKind, ScanResult};
use crate::rules::Selection;
use std::fmt::Write;

pub fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// CSV with one row per file. With a selection, adds whether each file is the keeper or selected.
pub fn to_csv(r: &ScanResult, sel: Option<&Selection>) -> String {
    let mut o = String::from("group,kind,score,detector,path,size,mtime_ns,protected,width,height,duration_s,bitrate_kbps");
    if sel.is_some() {
        o.push_str(",keeper,selected");
    }
    o.push('\n');
    for (gi, g) in r.groups.iter().enumerate() {
        for &m in &g.members {
            let f = &r.files[m];
            let _ = write!(
                o,
                "{},{},{},{},{},{},{},{},{},{},{},{}",
                gi + 1,
                match g.kind {
                    MatchKind::Exact => "identical",
                    MatchKind::Similar => "similar",
                },
                g.score,
                g.detector,
                csv_field(&f.path.to_string_lossy()),
                f.size,
                f.mtime_ns,
                f.reference,
                f.media.width.map(|v| v.to_string()).unwrap_or_default(),
                f.media.height.map(|v| v.to_string()).unwrap_or_default(),
                f.media.duration_s.map(|v| format!("{:.1}", v)).unwrap_or_default(),
                f.media.bitrate_kbps.map(|v| v.to_string()).unwrap_or_default(),
            );
            if let Some(s) = sel {
                let _ = write!(o, ",{},{}", s.keeper.get(gi) == Some(&m), s.marked.get(m).copied().unwrap_or(false));
            }
            o.push('\n');
        }
    }
    o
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
