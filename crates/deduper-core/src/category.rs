//! File type detection: magic bytes first, extension second.
use crate::model::Category;
use std::path::Path;

pub fn ext_lower(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default()
}

pub fn by_extension(ext: &str) -> Category {
    match ext {
        "jpg" | "jpeg" | "jpe" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "heic" | "heif" | "avif" | "cr2" | "cr3" | "nef" | "nrw" | "arw" | "srf"
        | "sr2" | "dng" | "orf" | "rw2" | "raf" | "pef" | "srw" | "x3f" | "3fr" | "erf" | "kdc" | "mrw" => Category::Photo,
        "mp4" | "m4v" | "mkv" | "mov" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg" | "3gp" | "ts" | "mts" | "m2ts" => Category::Video,
        "mp3" | "flac" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "wav" | "wma" | "alac" | "aiff" | "aif" | "ape" | "wv" => Category::Music,
        "epub" | "mobi" | "azw" | "azw3" | "prc" | "fb2" | "djvu" | "cbz" | "cbr" => Category::Ebook,
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "markdown" | "tex" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" | "odp" | "csv" | "html"
        | "htm" | "pages" | "key" | "numbers" => Category::Document,
        _ => Category::Other,
    }
}

/// Detect by the first bytes of the file. Returns None when unknown.
pub fn by_magic(head: &[u8], ext: &str) -> Option<Category> {
    let h = head;
    let starts = |m: &[u8]| h.len() >= m.len() && &h[..m.len()] == m;
    if starts(&[0xFF, 0xD8, 0xFF]) || starts(b"\x89PNG") || starts(b"GIF8") || starts(b"BM") && ext == "bmp" || starts(b"II*\0") || starts(b"MM\0*") {
        return Some(Category::Photo);
    }
    if starts(b"RIFF") && h.len() >= 12 {
        return match &h[8..12] {
            b"WEBP" => Some(Category::Photo),
            b"WAVE" => Some(Category::Music),
            b"AVI " => Some(Category::Video),
            _ => None,
        };
    }
    if h.len() >= 12 && &h[4..8] == b"ftyp" {
        let brand = &h[8..12];
        return Some(match brand {
            b"heic" | b"heix" | b"hevc" | b"mif1" | b"msf1" | b"avif" | b"avis" | b"crx " => Category::Photo,
            b"M4A " | b"M4B " | b"M4P " => Category::Music,
            _ => Category::Video,
        });
    }
    if starts(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(Category::Video); // Matroska / WebM
    }
    if starts(b"ID3") || starts(b"fLaC") || starts(b"OggS") || (h.len() > 1 && h[0] == 0xFF && h[1] & 0xE0 == 0xE0 && ext == "mp3") {
        return Some(Category::Music);
    }
    if starts(b"%PDF") {
        return Some(Category::Document);
    }
    if starts(b"PK\x03\x04") {
        // Zip container: EPUB declares its mimetype as the first entry.
        if h.len() >= 58 && &h[30..38] == b"mimetype" && h[38..].starts_with(b"application/epub+zip") {
            return Some(Category::Ebook);
        }
        return None; // docx/odt/xlsx/cbz: fall back to extension
    }
    if h.len() >= 68 && &h[60..68] == b"BOOKMOBI" {
        return Some(Category::Ebook);
    }
    None
}

pub fn detect(path: &Path, head: &[u8]) -> Category {
    let ext = ext_lower(path);
    by_magic(head, &ext).unwrap_or_else(|| by_extension(&ext))
}

/// Bytes of the file's head that `detect` looks at.
pub const HEAD_LEN: usize = 68;

/// A category as one byte (for caches), and back.
pub fn to_byte(c: Category) -> u8 {
    Category::ALL.iter().position(|x| *x == c).unwrap_or(Category::ALL.len() - 1) as u8
}
pub fn from_byte(b: u8) -> Option<Category> {
    Category::ALL.get(b as usize).copied()
}

/// Camera RAW formats (decoded through their embedded JPEG preview).
pub fn is_raw(ext: &str) -> bool {
    matches!(ext, "cr2" | "cr3" | "nef" | "nrw" | "arw" | "srf" | "sr2" | "dng" | "orf" | "rw2" | "raf" | "pef" | "srw" | "x3f" | "3fr" | "erf" | "kdc" | "mrw")
}
