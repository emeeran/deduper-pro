//! Photo similarity: EXIF-rotated, downscaled pHash + dHash.
use super::hashing::{dhash_9x8, hamming, phash_32, BkTree, Dsu};
use crate::model::{FileEntry, MediaInfo, Thresholds};
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};
use std::io::BufReader;
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub struct PhotoPrint {
    pub phash: u64,
    pub dhash: u64,
    pub width: u32,
    pub height: u32,
}

impl PhotoPrint {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(24);
        v.extend_from_slice(&self.phash.to_le_bytes());
        v.extend_from_slice(&self.dhash.to_le_bytes());
        v.extend_from_slice(&self.width.to_le_bytes());
        v.extend_from_slice(&self.height.to_le_bytes());
        v
    }
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() != 24 {
            return None;
        }
        Some(PhotoPrint {
            phash: u64::from_le_bytes(b[0..8].try_into().ok()?),
            dhash: u64::from_le_bytes(b[8..16].try_into().ok()?),
            width: u32::from_le_bytes(b[16..20].try_into().ok()?),
            height: u32::from_le_bytes(b[20..24].try_into().ok()?),
        })
    }
}

pub struct ExifFacts {
    pub orientation: u32,
    pub taken: Option<String>,
    pub fields: u32,
}

pub fn read_exif(path: &Path) -> ExifFacts {
    let mut facts = ExifFacts { orientation: 1, taken: None, fields: 0 };
    let Ok(f) = std::fs::File::open(path) else { return facts };
    let Ok(ex) = exif::Reader::new().read_from_container(&mut BufReader::new(f)) else { return facts };
    facts.fields = ex.fields().count() as u32;
    if let Some(o) = ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)) {
        facts.orientation = o;
    }
    if let Some(d) = ex.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY) {
        facts.taken = Some(d.display_value().to_string());
    }
    facts
}

fn orient(img: DynamicImage, o: u32) -> DynamicImage {
    match o {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

/// Largest embedded JPEG inside a camera RAW file (every common RAW format carries a full-size or
/// large preview). Scans the first 64 MiB for JPEG start markers and keeps the largest that decodes.
pub fn raw_preview(path: &Path) -> Result<DynamicImage, String> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path).map_err(|e| e.to_string())?.take(64 << 20).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    let mut cands: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 4 < buf.len() {
        if buf[i] == 0xFF && buf[i + 1] == 0xD8 && buf[i + 2] == 0xFF && matches!(buf[i + 3], 0xDB | 0xE0 | 0xE1 | 0xC0 | 0xC4 | 0xDD | 0xFE) {
            // Find the matching end marker; use the last FFD9 before the next SOI-or-EOF as a bound.
            let start = i;
            let mut j = i + 4;
            let mut end = None;
            while j + 1 < buf.len() {
                if buf[j] == 0xFF && buf[j + 1] == 0xD9 {
                    end = Some(j + 2);
                    // Skip ahead past nested thumbnails: keep scanning a little for a later EOI.
                    if j + 2 < buf.len() && !(buf[j + 2] == 0xFF && buf.get(j + 3) == Some(&0xD8)) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            if let Some(e) = end {
                if e - start > 16 * 1024 {
                    cands.push((start, e));
                }
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    cands.sort_by_key(|(s, e)| std::cmp::Reverse(e - s));
    for (s, e) in cands.into_iter().take(4) {
        if let Ok(img) = image::load_from_memory_with_format(&buf[s..e], image::ImageFormat::Jpeg) {
            if img.width() >= 160 {
                return Ok(img);
            }
        }
    }
    Err("no usable preview inside this RAW file".into())
}

/// HEIC/HEIF/AVIF through libheif's command-line decoder (or FFmpeg), into a temporary PNG.
fn heif_decode(path: &Path) -> Result<DynamicImage, String> {
    let tmp = super::tools::TempPath::new("png");
    let ok = if let Some(h) = super::tools::heif_convert() {
        std::process::Command::new(h)
            .arg(path)
            .arg(&tmp.0)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        false
    };
    let ok = ok
        || super::tools::ffmpeg().is_some_and(|f| {
            std::process::Command::new(f)
                .args(["-v", "error", "-y", "-i"])
                .arg(path)
                .args(["-frames:v", "1", "-vf", "scale=512:-2"])
                .arg(&tmp.0)
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        });
    if !ok || !tmp.0.exists() {
        return Err("HEIC/AVIF decoder not available (install libheif-examples)".into());
    }
    image::open(&tmp.0).map_err(|e| e.to_string())
}

/// Decode any supported photo: built-in codecs, RAW previews, or libheif for HEIC/AVIF.
pub fn decode(path: &Path) -> Result<DynamicImage, String> {
    let ext = crate::category::ext_lower(path);
    if crate::category::is_raw(&ext) {
        return raw_preview(path);
    }
    if matches!(ext.as_str(), "heic" | "heif" | "hif" | "avif") {
        return heif_decode(path);
    }
    let reader = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
    match reader.decode() {
        Ok(i) => Ok(i),
        // Mislabelled HEIC/AVIF files are common (phones rename them .jpg).
        Err(e) => heif_decode(path).map_err(|_| e.to_string()),
    }
}

/// Variance of a 3x3 Laplacian over a grey image: higher is sharper.
pub fn sharpness(gray: &image::GrayImage) -> f32 {
    let (w, h) = gray.dimensions();
    if w < 3 || h < 3 {
        return 0.0;
    }
    let px = |x: u32, y: u32| gray.get_pixel(x, y).0[0] as f32;
    let (mut sum, mut sum2, mut n) = (0f64, 0f64, 0f64);
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let l = 4.0 * px(x, y) - px(x - 1, y) - px(x + 1, y) - px(x, y - 1) - px(x, y + 1);
            sum += l as f64;
            sum2 += (l * l) as f64;
            n += 1.0;
        }
    }
    let mean = sum / n;
    (sum2 / n - mean * mean) as f32
}

/// Fingerprint an image file. Returns the print and media facts.
pub fn fingerprint(path: &Path) -> Result<(PhotoPrint, MediaInfo), String> {
    let facts = read_exif(path);
    let mut img = decode(path)?;
    let (w0, h0) = img.dimensions();
    // Shrink early: hashing only needs 32x32.
    if w0 > 512 || h0 > 512 {
        img = img.thumbnail(256, 256);
    }
    let img = orient(img, facts.orientation);
    let (w, h) = if facts.orientation >= 5 { (h0, w0) } else { (w0, h0) };
    let gray = img.to_luma8();
    let sharp = {
        let g = if gray.width() > 256 || gray.height() > 256 { image::imageops::thumbnail(&gray, 256, 256) } else { gray.clone() };
        sharpness(&g)
    };
    let small = image::imageops::resize(&gray, 32, 32, FilterType::Triangle);
    let tiny = image::imageops::resize(&gray, 9, 8, FilterType::Triangle);
    let print = PhotoPrint { phash: phash_32(small.as_raw()), dhash: dhash_9x8(tiny.as_raw()), width: w, height: h };
    let ext = crate::category::ext_lower(path);
    let media = MediaInfo {
        width: Some(w),
        height: Some(h),
        lossless: Some(matches!(ext.as_str(), "png" | "tif" | "tiff" | "bmp") || crate::category::is_raw(&ext)),
        sharpness: Some(sharp),
        taken: facts.taken,
        metadata_fields: facts.fields,
        ..Default::default()
    };
    Ok((print, media))
}

/// Cluster photos. `items` are (file index, print). Returns clusters of file indices with a score.
pub fn cluster(items: &[(usize, PhotoPrint)], th: &Thresholds) -> Vec<(Vec<usize>, u8)> {
    cluster_with(items, th, &|_, _| false)
}

/// Like `cluster`, but never links two files for which `blocked(file_a, file_b)` is true
/// (used to keep RAW+JPEG pairs of the same shot apart).
pub fn cluster_with(items: &[(usize, PhotoPrint)], th: &Thresholds, blocked: &dyn Fn(usize, usize) -> bool) -> Vec<(Vec<usize>, u8)> {
    let mut tree = BkTree::new();
    for (k, (_, p)) in items.iter().enumerate() {
        tree.insert(p.phash, k);
    }
    let mut dsu = Dsu::new(items.len());
    let mut worst = vec![0u32; items.len()];
    let mut out = Vec::new();
    for (k, (_, p)) in items.iter().enumerate() {
        out.clear();
        tree.query(p.phash, th.photo_phash, &mut out);
        for &j in &out {
            if j <= k {
                continue;
            }
            let q = &items[j].1;
            if blocked(items[k].0, items[j].0) {
                continue;
            }
            if hamming(p.dhash, q.dhash) <= th.photo_dhash {
                // Aspect ratio must roughly agree (guards against crops of the same scene).
                let ra = p.width as f32 / p.height.max(1) as f32;
                let rb = q.width as f32 / q.height.max(1) as f32;
                if (ra - rb).abs() / ra.max(rb) > 0.05 {
                    continue;
                }
                dsu.union(k, j);
                let d = hamming(p.phash, q.phash);
                worst[k] = worst[k].max(d);
                worst[j] = worst[j].max(d);
            }
        }
    }
    dsu.clusters()
        .into_iter()
        .map(|c| {
            let w = c.iter().map(|&k| worst[k]).max().unwrap_or(0);
            let score = (100.0 - w as f32 * 100.0 / 64.0).round() as u8;
            (c.iter().map(|&k| items[k].0).collect(), score)
        })
        .collect()
}

/// Higher is better: resolution first, then sharpness (picks the best frame of a burst).
pub fn quality_key(f: &FileEntry) -> u64 {
    let px = f.media.width.unwrap_or(0) as u64 * f.media.height.unwrap_or(0) as u64;
    let sharp = f.media.sharpness.unwrap_or(0.0).clamp(0.0, 65535.0) as u64;
    (px << 16) | sharp
}
