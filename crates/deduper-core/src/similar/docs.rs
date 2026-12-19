//! Document and ebook similarity: normalized text -> word 3-shingles -> MinHash + LSH,
//! plus ebook metadata (ISBN, title, author).
use super::tools;
use crate::model::{Category, MediaInfo, Thresholds};
use std::io::Read;
use std::path::Path;
use std::process::Command;
use xxhash_rust::xxh3::xxh3_64_with_seed;

pub const PERMS: usize = 128;
/// Words per shingle: three tolerates light edits (a changed word touches three shingles).
const SHINGLE: usize = 3;
const BANDS: usize = 32;
const ROWS: usize = PERMS / BANDS;
pub(crate) const MAX_CHARS: usize = 400_000;
/// Every format is compared on its first this-many words (about 50-80 book pages), so a PDF, its
/// text export and an EPUB of the same book cover the same span whatever their length.
pub const SPAN_WORDS: usize = 20_000;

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
        let minhash = b[p..].as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect();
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
    let mut names: Vec<String> = z.file_names().filter_map(|n| n.ok()).filter(|n| pred(n)).map(|s| s.into_owned()).collect();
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
        "mobi" | "azw" | "azw3" | "prc" => {
            let m = mobi::read(path)?;
            ex.text = m.text;
            ex.title = m.title;
            ex.author = m.author;
            ex.isbn = m.isbn;
        }
        "pdf" => {
            ex.text = pdf_text(path)?;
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

/// The text of a PDF, read until it holds `SPAN_WORDS` words (pdftotext is stopped there, so a
/// long book costs no more than its opening chapters).
fn pdf_text(path: &Path) -> Result<String, String> {
    let tool = tools::pdftotext().ok_or("pdftotext not installed")?;
    let mut child = Command::new(tool)
        .args(["-q", "-enc", "UTF-8"])
        .arg(path)
        .arg("-")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut out = child.stdout.take().ok_or("pdftotext gave no output")?;
    let mut bytes = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    let mut checked = 0;
    loop {
        let n = out.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        // Counting words is cheap but not free: count again only after enough new text.
        let enough = bytes.len() >= MAX_CHARS * 4
            || (bytes.len() - checked >= (128 << 10) && {
                checked = bytes.len();
                normalize_words(&String::from_utf8_lossy(&bytes)).len() > SPAN_WORDS
            });
        if enough {
            let _ = child.kill();
            break;
        }
    }
    let _ = child.wait();
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn normalize_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

pub fn minhash(words: &[String]) -> Vec<u64> {
    let mut mins = vec![u64::MAX; PERMS];
    if words.len() < SHINGLE {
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
    for w in words.windows(SHINGLE) {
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

/// Comic archives: one perceptual hash per page; the page hashes stand in for words.
fn cbz_pages(path: &Path) -> Result<Vec<String>, String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    let mut names: Vec<String> = (0..z.len())
        .filter_map(|i| z.by_index(i).ok().and_then(|e| e.name().ok().map(|n| n.into_owned())))
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            l.ends_with(".jpg") || l.ends_with(".jpeg") || l.ends_with(".png") || l.ends_with(".webp") || l.ends_with(".gif")
        })
        .collect();
    names.sort();
    let mut out = Vec::new();
    for n in names.iter().take(400) {
        let mut buf = Vec::new();
        if let Ok(mut e) = z.by_name(n) {
            if e.size() > 64 << 20 {
                continue;
            }
            e.read_to_end(&mut buf).ok();
        }
        if let Ok(img) = image::load_from_memory(&buf) {
            let small = image::imageops::resize(&img.thumbnail(256, 256).to_luma8(), 32, 32, image::imageops::FilterType::Triangle);
            out.push(format!("{:016x}", super::hashing::phash_32(small.as_raw())));
        }
    }
    Ok(out)
}

pub fn fingerprint(path: &Path, _cat: Category) -> Result<(DocPrint, MediaInfo), String> {
    if crate::category::ext_lower(path) == "cbz" {
        let pages = cbz_pages(path)?;
        if pages.len() < 3 {
            return Err("too few pages to compare".into());
        }
        // Comics are matched page by page (see `cluster`); the page hashes ride in the title field.
        let print =
            DocPrint { minhash: vec![u64::MAX; PERMS], isbn: String::new(), title: format!("cbz:{}", pages.join(",")), author: String::new(), words: 20 };
        return Ok((print, MediaInfo::default()));
    }
    let ex = extract(path)?;
    let mut words = normalize_words(&ex.text);
    words.truncate(SPAN_WORDS);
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
    let mut edges: Vec<(usize, usize, u8)> = Vec::new();
    let mut link = |a: usize, b: usize, s: u8| edges.push((a, b, s));
    // ISBN is a strong signal on its own.
    let mut by_isbn: HashMap<&str, Vec<usize>> = HashMap::new();
    for (k, (_, p)) in items.iter().enumerate() {
        if !p.isbn.is_empty() {
            by_isbn.entry(&p.isbn).or_default().push(k);
        }
    }
    for v in by_isbn.values() {
        // Every edition shares the ISBN, so each pair is a direct match.
        for (i, &a) in v.iter().enumerate().take(200) {
            for &b in &v[i + 1..v.len().min(200)] {
                link(a, b, 99);
            }
        }
    }
    // Comics: share of pages with a perceptual match (pHash distance <= 8).
    let comics: Vec<(usize, Vec<u64>)> = items
        .iter()
        .enumerate()
        .filter_map(|(k, (_, p))| p.title.strip_prefix("cbz:").map(|h| (k, h.split(',').filter_map(|x| u64::from_str_radix(x, 16).ok()).collect())))
        .collect();
    for i in 0..comics.len() {
        for j in i + 1..comics.len() {
            let (a, pa) = &comics[i];
            let (b, pb) = &comics[j];
            let (n, m) = (pa.len(), pb.len());
            if n.min(m) * 10 < n.max(m) * 8 {
                continue;
            }
            let matched = pa.iter().filter(|x| pb.iter().any(|y| super::hashing::hamming(**x, *y) <= 8)).count();
            let frac = matched as f32 / n.max(m) as f32;
            if frac >= th.doc_jaccard.min(0.9) {
                link(*a, *b, (frac * 100.0).round() as u8);
            }
        }
    }
    // LSH bands on MinHash -> candidate pairs -> Jaccard estimate.
    let mut buckets: HashMap<(usize, u64), Vec<usize>> = HashMap::new();
    for (k, (_, p)) in items.iter().enumerate() {
        // Comics carry no text print (theirs is a placeholder), only their pages, compared above.
        if p.minhash.len() != PERMS || p.words < 20 || p.title.starts_with("cbz:") {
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
                    link(a, b, (jac * 100.0).round() as u8);
                }
            }
        }
    }
    // Every member must match its group's centre directly (no chains of near-misses).
    super::hashing::star_clusters(items.len(), &edges).into_iter().map(|(c, score)| (c.iter().map(|&k| items[k].0).collect(), score)).collect()
}

/// MOBI / AZW / AZW3 (KF8) text: PalmDB records with PalmDOC compression, plus EXTH metadata.
/// HUFF/CDIC-compressed (rare, old Amazon) and DRM-protected books are reported, not guessed.
pub mod mobi {
    use std::path::Path;

    pub struct Book {
        pub text: String,
        pub title: String,
        pub author: String,
        pub isbn: String,
    }

    fn be16(b: &[u8], o: usize) -> Option<usize> {
        Some(u16::from_be_bytes(b.get(o..o + 2)?.try_into().ok()?) as usize)
    }
    fn be32(b: &[u8], o: usize) -> Option<usize> {
        Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?) as usize)
    }

    pub fn palmdoc_decompress(src: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::with_capacity(src.len() * 2);
        let mut i = 0;
        while i < src.len() {
            let c = src[i];
            i += 1;
            match c {
                1..=8 => {
                    let n = (c as usize).min(src.len() - i);
                    out.extend_from_slice(&src[i..i + n]);
                    i += n;
                }
                0x80..=0xBF => {
                    if i >= src.len() {
                        break;
                    }
                    let pair = ((c as usize) << 8) | src[i] as usize;
                    i += 1;
                    let dist = (pair >> 3) & 0x7FF;
                    let len = (pair & 7) + 3;
                    if dist == 0 || dist > out.len() {
                        continue;
                    }
                    let start = out.len() - dist;
                    for k in 0..len {
                        let b = out[start + k];
                        out.push(b);
                    }
                }
                0xC0..=0xFF => {
                    out.push(b' ');
                    out.push(c ^ 0x80);
                }
                _ => out.push(c),
            }
        }
        out
    }

    /// Size of the trailing entries the MOBI "extra data flags" append to a text record.
    fn trailing_size(rec: &[u8], flags: usize) -> usize {
        let mut size = 0usize;
        let mut f = flags >> 1;
        while f != 0 {
            if f & 1 == 1 {
                // Backward-encoded variable-width integer at the end of what remains.
                let end = rec.len().saturating_sub(size);
                let mut v = 0usize;
                let mut shift = 0;
                let mut pos = end;
                while pos > 0 && shift < 28 {
                    pos -= 1;
                    let b = rec[pos] as usize;
                    v |= (b & 0x7F) << shift;
                    shift += 7;
                    if b & 0x80 != 0 {
                        break;
                    }
                }
                size += v;
            }
            f >>= 1;
        }
        if flags & 1 == 1 {
            let end = rec.len().saturating_sub(size);
            if end > 0 {
                size += (rec[end - 1] & 3) as usize + 1;
            }
        }
        size
    }

    pub fn read(path: &Path) -> Result<Book, String> {
        let b = std::fs::read(path).map_err(|e| e.to_string())?;
        if b.len() < 78 + 8 || &b[60..68] != b"BOOKMOBI" && &b[60..68] != b"TEXtREAd" {
            return Err("not a MOBI/PalmDOC file".into());
        }
        let nrec = be16(&b, 76).ok_or("bad header")?;
        let rec_off = |i: usize| be32(&b, 78 + i * 8);
        let r0 = rec_off(0).ok_or("bad record table")?;
        let compression = be16(&b, r0).ok_or("bad record 0")?;
        let text_recs = be16(&b, r0 + 8).ok_or("bad record 0")?;
        let encryption = be16(&b, r0 + 12).unwrap_or(0);
        if encryption != 0 {
            return Err("DRM-protected ebook".into());
        }
        if compression == 17480 {
            return Err("HUFF/CDIC-compressed MOBI is not supported".into());
        }
        let mut book = Book { text: String::new(), title: String::new(), author: String::new(), isbn: String::new() };
        let mut utf8 = true;
        let mut extra_flags = 0;
        if b.get(r0 + 16..r0 + 20) == Some(b"MOBI") {
            let hlen = be32(&b, r0 + 20).unwrap_or(0);
            utf8 = be32(&b, r0 + 28) == Some(65001);
            if hlen >= 0xE4 {
                extra_flags = be16(&b, r0 + 0xF2).unwrap_or(0);
            }
            // Full name.
            if let (Some(no), Some(nl)) = (be32(&b, r0 + 0x54), be32(&b, r0 + 0x58)) {
                if let Some(n) = b.get(r0 + no..r0 + no + nl) {
                    book.title = String::from_utf8_lossy(n).into_owned();
                }
            }
            // EXTH block: 100 author, 503 title, 104 ISBN.
            let exth_flag = be32(&b, r0 + 0x80).unwrap_or(0);
            let e = r0 + 16 + hlen;
            if exth_flag & 0x40 != 0 && b.get(e..e + 4) == Some(b"EXTH") {
                let count = be32(&b, e + 8).unwrap_or(0);
                let mut p = e + 12;
                for _ in 0..count.min(1000) {
                    let (Some(t), Some(l)) = (be32(&b, p), be32(&b, p + 4)) else { break };
                    if l < 8 {
                        break;
                    }
                    let data = b.get(p + 8..p + l).map(|d| String::from_utf8_lossy(d).trim().to_string()).unwrap_or_default();
                    match t {
                        100 if book.author.is_empty() => book.author = data,
                        503 => book.title = data,
                        104 => book.isbn = data.chars().filter(|c| c.is_ascii_digit() || *c == 'X').collect(),
                        _ => {}
                    }
                    p += l;
                }
            }
        }
        let mut raw = Vec::new();
        for i in 1..=text_recs.min(nrec.saturating_sub(1)) {
            let (Some(s), e) = (rec_off(i), rec_off(i + 1).unwrap_or(b.len())) else { break };
            let Some(rec) = b.get(s..e.min(b.len())) else { break };
            let rec = &rec[..rec.len().saturating_sub(trailing_size(rec, extra_flags))];
            match compression {
                2 => raw.extend(palmdoc_decompress(rec)),
                _ => raw.extend_from_slice(rec),
            }
            if raw.len() > super::MAX_CHARS * 6 {
                break;
            }
        }
        let text = if utf8 { String::from_utf8_lossy(&raw).into_owned() } else { raw.iter().map(|&c| c as char).collect() };
        book.text = super::strip_tags(&text);
        Ok(book)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comic(pages: &[u64]) -> DocPrint {
        let hex: Vec<String> = pages.iter().map(|p| format!("{:016x}", p)).collect();
        DocPrint { minhash: vec![u64::MAX; PERMS], isbn: String::new(), title: format!("cbz:{}", hex.join(",")), author: String::new(), words: 20 }
    }

    #[test]
    fn different_comics_are_not_matched_by_their_placeholder_text_print() {
        // Page hashes far apart (64 bits differ), so only the text print could link them.
        let a = comic(&[0, 0x00FF_00FF_00FF_00FF, 0x0F0F_0F0F_0F0F_0F0F]);
        let b = comic(&[u64::MAX, 0xFF00_FF00_FF00_FF00, 0xF0F0_F0F0_F0F0_F0F0]);
        let same = comic(&[0, 0x00FF_00FF_00FF_00FF, 0x0F0F_0F0F_0F0F_0F0F]);
        let groups = cluster(&[(0, a), (1, b), (2, same)], &crate::model::Thresholds::default());
        assert_eq!(groups.len(), 1, "{:?}", groups);
        assert_eq!(groups[0].0.iter().copied().collect::<std::collections::BTreeSet<_>>(), [0, 2].into());
    }

    fn words(n: usize, seed: usize) -> String {
        (0..n).map(|i| format!("w{}", (i * 7919 + seed * 104_729) % 50_000)).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn long_documents_compare_on_the_same_span() {
        // A long text and a copy cut just past SPAN_WORDS (what a stopped PDF read gives) get the
        // same print, however long the original is.
        let d = tempfile::tempdir().unwrap();
        let full = words(SPAN_WORDS * 3, 1);
        let cut: String = full.split(' ').take(SPAN_WORDS + 500).collect::<Vec<_>>().join(" ");
        std::fs::write(d.path().join("full.txt"), &full).unwrap();
        std::fs::write(d.path().join("cut.txt"), &cut).unwrap();
        let (a, _) = fingerprint(&d.path().join("full.txt"), Category::Document).unwrap();
        let (b, _) = fingerprint(&d.path().join("cut.txt"), Category::Document).unwrap();
        assert_eq!(a.words as usize, SPAN_WORDS);
        assert_eq!(jaccard(&a.minhash, &b.minhash), 1.0);
    }
}
