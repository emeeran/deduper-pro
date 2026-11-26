//! Document and ebook similarity: normalized text -> word 5-shingles -> MinHash + LSH,
//! plus ebook metadata (ISBN, title, author).
use super::tools;
use crate::model::{Category, MediaInfo, Thresholds};
use std::io::Read;
use std::path::Path;
use std::process::Command;
use xxhash_rust::xxh3::xxh3_64_with_seed;

pub const PERMS: usize = 128;
const BANDS: usize = 32;
const ROWS: usize = PERMS / BANDS;
const MAX_CHARS: usize = 400_000;

#[derive(Clone, Debug, Default)]
pub struct DocPrint {
    pub minhash: Vec<u64>,
    pub isbn: String,
    pub title: String,
    pub author: String,
    pub words: u32,
}

impl DocPrint {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::new();
        for s in [&self.isbn, &self.title, &self.author] {
            v.extend_from_slice(&(s.len() as u32).to_le_bytes());
            v.extend_from_slice(s.as_bytes());
        }
        v.extend_from_slice(&self.words.to_le_bytes());
        for m in &self.minhash {
            v.extend_from_slice(&m.to_le_bytes());
        }
        v
    }
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut p = 0;
        let mut strs = Vec::new();
        for _ in 0..3 {
            let n = u32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?) as usize;
            p += 4;
            strs.push(String::from_utf8(b.get(p..p + n)?.to_vec()).ok()?);
            p += n;
        }
        let words = u32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?);
        p += 4;
        let minhash = b[p..].chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
        Some(DocPrint { minhash, isbn: strs[0].clone(), title: strs[1].clone(), author: strs[2].clone(), words })
    }
}

/// Strip XML/HTML tags and decode the few entities that matter.
pub fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len() / 2);
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
}

fn zip_entries(path: &Path, pred: impl Fn(&str) -> bool) -> Result<Vec<(String, String)>, String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    let mut names: Vec<String> = z.file_names().filter(|n| pred(n)).map(|s| s.to_string()).collect();
    names.sort();
    let mut out = Vec::new();
    let mut total = 0;
    for n in names {
        let mut e = z.by_name(&n).map_err(|e| e.to_string())?;
        let mut s = String::new();
        let _ = (&mut e).take(8 << 20).read_to_string(&mut s);
        total += s.len();
        out.push((n, s));
        if total > MAX_CHARS * 4 {
            break;
        }
    }
    Ok(out)
}

fn tag_text(xml: &str, tag: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = xml;
    while let Some(i) = rest.find(&format!("<{}", tag)) {
        rest = &rest[i..];
        let Some(gt) = rest.find('>') else { break };
        let after = &rest[gt + 1..];
        let Some(end) = after.find(&format!("</{}", tag)) else { break };
        out.push(strip_tags(&after[..end]).trim().to_string());
        rest = &after[end..];
    }
    out
}

pub struct Extracted {
    pub text: String,
    pub isbn: String,
    pub title: String,
    pub author: String,
}

pub fn extract(path: &Path) -> Result<Extracted, String> {
    let ext = crate::category::ext_lower(path);
    let mut ex = Extracted { text: String::new(), isbn: String::new(), title: String::new(), author: String::new() };
    match ext.as_str() {
        "txt" | "md" | "markdown" | "csv" | "tex" | "rtf" => {
            let mut s = String::new();
            std::fs::File::open(path).map_err(|e| e.to_string())?.take((MAX_CHARS * 4) as u64).read_to_string(&mut s).ok();
            if s.is_empty() {
                let b = std::fs::read(path).map_err(|e| e.to_string())?;
                s = String::from_utf8_lossy(&b[..b.len().min(MAX_CHARS * 4)]).into_owned();
            }
            ex.text = if ext == "rtf" { s.split_whitespace().filter(|w| !w.starts_with('\\') && !w.starts_with('{')).collect::<Vec<_>>().join(" ") } else { s };
        }
        "html" | "htm" => ex.text = strip_tags(&std::fs::read_to_string(path).map_err(|e| e.to_string())?),
        "docx" => ex.text = zip_entries(path, |n| n == "word/document.xml")?.into_iter().map(|(_, s)| strip_tags(&s)).collect(),
        "pptx" => ex.text = zip_entries(path, |n| n.starts_with("ppt/slides/slide"))?.into_iter().map(|(_, s)| strip_tags(&s)).collect(),
        "odt" | "odp" | "ods" => ex.text = zip_entries(path, |n| n == "content.xml")?.into_iter().map(|(_, s)| strip_tags(&s)).collect(),
        "epub" => {
            let entries = zip_entries(path, |n| {
                let l = n.to_ascii_lowercase();
                l.ends_with(".opf") || l.ends_with(".xhtml") || l.ends_with(".html") || l.ends_with(".htm")
            })?;
            for (n, s) in &entries {
                if n.to_ascii_lowercase().ends_with(".opf") {
                    ex.title = tag_text(s, "dc:title").into_iter().next().unwrap_or_default();
                    ex.author = tag_text(s, "dc:creator").into_iter().next().unwrap_or_default();
                    for id in tag_text(s, "dc:identifier") {
                        let digits: String = id.chars().filter(|c| c.is_ascii_digit() || *c == 'X').collect();
                        if digits.len() == 13 || digits.len() == 10 {
                            ex.isbn = digits;
                        }
                    }
                } else {
                    ex.text.push_str(&strip_tags(s));
                    ex.text.push(' ');
                }
            }
        }
        "pdf" => {
            let tool = tools::pdftotext().ok_or("pdftotext not installed")?;
            let out = Command::new(tool).args(["-q", "-l", "60", "-enc", "UTF-8"]).arg(path).arg("-").output().map_err(|e| e.to_string())?;
            ex.text = String::from_utf8_lossy(&out.stdout).into_owned();
            // PDF metadata title/author via pdfinfo-like parsing is skipped; text carries the signal.
        }
        _ => return Err(format!("text extraction not supported for .{}", ext)),
    }
    if ex.text.len() > MAX_CHARS * 4 {
        let mut cut = MAX_CHARS * 4;
        while !ex.text.is_char_boundary(cut) {
            cut -= 1;
        }
        ex.text.truncate(cut);
    }
    Ok(ex)
}

pub fn normalize_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

pub fn minhash(words: &[String]) -> Vec<u64> {
    let mut mins = vec![u64::MAX; PERMS];
    if words.len() < 5 {
        if words.is_empty() {
            return mins;
        }
        let joined = words.join(" ");
        for (p, m) in mins.iter_mut().enumerate() {
            *m = xxh3_64_with_seed(joined.as_bytes(), p as u64);
        }
        return mins;
    }
    let mut buf = String::new();
    for w in words.windows(5) {
        buf.clear();
        for (i, s) in w.iter().enumerate() {
            if i > 0 {
                buf.push(' ');
            }
            buf.push_str(s);
        }
        let base = xxh3_64_with_seed(buf.as_bytes(), 0x5eed);
        for (p, m) in mins.iter_mut().enumerate() {
            // Cheap independent permutations: mix the base hash with a per-permutation seed.
            let h = (base ^ (p as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            let h = h ^ (h >> 31);
            if h < *m {
                *m = h;
            }
        }
    }
    mins
}

pub fn jaccard(a: &[u64], b: &[u64]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    a.iter().zip(b).filter(|(x, y)| x == y).count() as f32 / a.len() as f32
}

pub fn fingerprint(path: &Path, _cat: Category) -> Result<(DocPrint, MediaInfo), String> {
    let ex = extract(path)?;
    let words = normalize_words(&ex.text);
    if words.len() < 20 && ex.isbn.is_empty() {
        return Err("too little text to compare".into());
    }
    let media = MediaInfo {
        title: (!ex.title.is_empty()).then(|| ex.title.clone()),
        artist: (!ex.author.is_empty()).then(|| ex.author.clone()),
        metadata_fields: [&ex.title, &ex.author, &ex.isbn].iter().filter(|s| !s.is_empty()).count() as u32,
        ..Default::default()
    };
    let print = DocPrint {
        minhash: minhash(&words),
        isbn: ex.isbn,
        title: super::audio::normalize(&ex.title),
        author: super::audio::normalize(&ex.author),
        words: words.len() as u32,
    };
    Ok((print, media))
}

pub fn cluster(items: &[(usize, DocPrint)], th: &Thresholds) -> Vec<(Vec<usize>, u8)> {
    use std::collections::HashMap;
    let mut dsu = super::hashing::Dsu::new(items.len());
    let mut worst = vec![100u8; items.len()];
    let mut link = |dsu: &mut super::hashing::Dsu, a: usize, b: usize, s: u8| {
        dsu.union(a, b);
        worst[a] = worst[a].min(s);
        worst[b] = worst[b].min(s);
    };
    // ISBN is a strong signal on its own.
    let mut by_isbn: HashMap<&str, Vec<usize>> = HashMap::new();
    for (k, (_, p)) in items.iter().enumerate() {
        if !p.isbn.is_empty() {
            by_isbn.entry(&p.isbn).or_default().push(k);
        }
    }
    for v in by_isbn.values() {
        for w in v.windows(2) {
            link(&mut dsu, w[0], w[1], 99);
        }
    }
    // LSH bands on MinHash -> candidate pairs -> Jaccard estimate.
    let mut buckets: HashMap<(usize, u64), Vec<usize>> = HashMap::new();
    for (k, (_, p)) in items.iter().enumerate() {
        if p.minhash.len() != PERMS || p.words < 20 {
            continue;
        }
        for b in 0..BANDS {
            let band = &p.minhash[b * ROWS..(b + 1) * ROWS];
            let mut h = 0xcbf29ce484222325u64;
            for x in band {
                h = (h ^ x).wrapping_mul(0x100000001b3);
            }
            buckets.entry((b, h)).or_default().push(k);
        }
    }
    let mut seen = std::collections::HashSet::new();
    for v in buckets.values() {
        if v.len() < 2 || v.len() > 500 {
            continue;
        }
        for i in 0..v.len() {
            for j in i + 1..v.len() {
                let (a, b) = (v[i].min(v[j]), v[i].max(v[j]));
                if !seen.insert((a, b)) {
                    continue;
                }
                let (pa, pb) = (&items[a].1, &items[b].1);
                let jac = jaccard(&pa.minhash, &pb.minhash);
                let meta_match = !pa.title.is_empty()
                    && strsim::jaro_winkler(&pa.title, &pb.title) >= 0.92
                    && (pa.author.is_empty() || pb.author.is_empty() || strsim::jaro_winkler(&pa.author, &pb.author) >= 0.92);
                if jac >= th.doc_jaccard || (meta_match && jac >= 0.6) {
                    link(&mut dsu, a, b, (jac * 100.0).round() as u8);
                }
            }
        }
    }
    dsu.clusters()
        .into_iter()
        .map(|c| {
            let w = c.iter().map(|&k| worst[k]).min().unwrap_or(100);
            (c.iter().map(|&k| items[k].0).collect(), w)
        })
        .collect()
}
