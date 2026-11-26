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

/// Fingerprint an image file. Returns the print and media facts.
pub fn fingerprint(path: &Path) -> Result<(PhotoPrint, MediaInfo), String> {
    let facts = read_exif(path);
    let reader = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
    let mut img = reader.decode().map_err(|e| e.to_string())?;
    let (w0, h0) = img.dimensions();
    // Shrink early: hashing only needs 32x32.
    if w0 > 512 || h0 > 512 {
        img = img.thumbnail(256, 256);
    }
    let img = orient(img, facts.orientation);
    let (w, h) = if facts.orientation >= 5 { (h0, w0) } else { (w0, h0) };
    let gray = img.to_luma8();
    let small = image::imageops::resize(&gray, 32, 32, FilterType::Triangle);
    let tiny = image::imageops::resize(&gray, 9, 8, FilterType::Triangle);
    let print = PhotoPrint { phash: phash_32(small.as_raw()), dhash: dhash_9x8(tiny.as_raw()), width: w, height: h };
    let ext = crate::category::ext_lower(path);
    let media = MediaInfo {
        width: Some(w),
        height: Some(h),
        lossless: Some(matches!(ext.as_str(), "png" | "tif" | "tiff" | "bmp" | "dng")),
        taken: facts.taken,
        metadata_fields: facts.fields,
        ..Default::default()
    };
    Ok((print, media))
}

/// Cluster photos. `items` are (file index, print). Returns clusters of file indices with a score.
pub fn cluster(items: &[(usize, PhotoPrint)], th: &Thresholds) -> Vec<(Vec<usize>, u8)> {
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

pub fn quality_key(f: &FileEntry) -> u64 {
    let px = f.media.width.unwrap_or(0) as u64 * f.media.height.unwrap_or(0) as u64;
    px
}
