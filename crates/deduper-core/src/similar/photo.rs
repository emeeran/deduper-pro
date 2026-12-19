//! Photo similarity: EXIF-rotated, downscaled pHash + dHash.
use super::hashing::{dhash_9x8, hamming, hamming_256, phash_256, phash_32, star_clusters, BkTree};
use crate::model::{FileEntry, MediaInfo, Thresholds};
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageDecoder};
use std::io::BufReader;
use std::path::Path;
use std::sync::{Condvar, Mutex};

/// The seven other ways a photo can be turned or mirrored, in `PhotoPrint::turned` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Mirror,
    Rotate90,
    Rotate180,
    Rotate270,
    /// Mirrored, then turned 90 degrees.
    Transpose,
    /// Upside-down mirror image.
    FlipVertical,
    /// Mirrored, then turned 270 degrees.
    Transverse,
}

pub const TURNS: [Turn; 7] = [Turn::Mirror, Turn::Rotate90, Turn::Rotate180, Turn::Rotate270, Turn::Transpose, Turn::FlipVertical, Turn::Transverse];

impl Turn {
    /// Whether width and height trade places.
    pub fn swaps_sides(self) -> bool {
        matches!(self, Turn::Rotate90 | Turn::Rotate270 | Turn::Transpose | Turn::Transverse)
    }

    fn apply(self, g: &image::GrayImage) -> image::GrayImage {
        use image::imageops::{flip_horizontal, flip_vertical, rotate180, rotate270, rotate90};
        match self {
            Turn::Mirror => flip_horizontal(g),
            Turn::Rotate90 => rotate90(g),
            Turn::Rotate180 => rotate180(g),
            Turn::Rotate270 => rotate270(g),
            Turn::Transpose => rotate90(&flip_horizontal(g)),
            Turn::FlipVertical => flip_vertical(g),
            Turn::Transverse => rotate270(&flip_horizontal(g)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PhotoPrint {
    pub phash: u64,
    pub dhash: u64,
    pub width: u32,
    pub height: u32,
    /// (pHash, dHash) of the photo turned each way in `TURNS`, so a mirrored or rotated copy
    /// (no EXIF orientation to undo it) is still found.
    pub turned: [(u64, u64); 7],
    /// 256-bit detail hash upright (index 0) and turned each way in `TURNS` (1..=7): checked last,
    /// it tells apart photos that only share a layout.
    pub detail: [[u64; 4]; 8],
}

const PRINT_BYTES: usize = 24 + 7 * 16 + 8 * 32;

impl PhotoPrint {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(PRINT_BYTES);
        v.extend_from_slice(&self.phash.to_le_bytes());
        v.extend_from_slice(&self.dhash.to_le_bytes());
        v.extend_from_slice(&self.width.to_le_bytes());
        v.extend_from_slice(&self.height.to_le_bytes());
        for (p, d) in &self.turned {
            v.extend_from_slice(&p.to_le_bytes());
            v.extend_from_slice(&d.to_le_bytes());
        }
        for w in self.detail.iter().flatten() {
            v.extend_from_slice(&w.to_le_bytes());
        }
        v
    }
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() != PRINT_BYTES {
            return None;
        }
        let u64_at = |o: usize| b[o..o + 8].try_into().ok().map(u64::from_le_bytes);
        let mut turned = [(0, 0); 7];
        for (i, t) in turned.iter_mut().enumerate() {
            *t = (u64_at(24 + i * 16)?, u64_at(32 + i * 16)?);
        }
        let mut detail = [[0u64; 4]; 8];
        for (i, w) in detail.iter_mut().flatten().enumerate() {
            *w = u64_at(136 + i * 8)?;
        }
        Some(PhotoPrint {
            phash: u64_at(0)?,
            dhash: u64_at(8)?,
            width: u32::from_le_bytes(b[16..20].try_into().ok()?),
            height: u32::from_le_bytes(b[20..24].try_into().ok()?),
            turned,
            detail,
        })
    }
}

/// pHash, dHash and detail hash of a grey image (any size).
fn hashes(gray: &image::GrayImage) -> (u64, u64, [u64; 4]) {
    let small = image::imageops::resize(gray, 32, 32, FilterType::Triangle);
    let tiny = image::imageops::resize(gray, 9, 8, FilterType::Triangle);
    let mid = image::imageops::resize(gray, 64, 64, FilterType::Triangle);
    (phash_32(small.as_raw()), dhash_9x8(tiny.as_raw()), phash_256(mid.as_raw()))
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
    raw_preview_scaled(path, 0).map(|(img, _)| img)
}

/// [`raw_preview`], decoded at reduced scale (see [`decode_small`]); also returns the preview's
/// full-size dimensions.
fn raw_preview_scaled(path: &Path, want: u32) -> Result<(DynamicImage, (u32, u32)), String> {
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
        let decoded = jpeg_scaled(&buf[s..e], want).or_else(|_| {
            image::load_from_memory_with_format(&buf[s..e], image::ImageFormat::Jpeg).map(|i| {
                let d = i.dimensions();
                (i, d)
            })
        });
        if let Ok((img, full)) = decoded {
            if full.0 >= 160 {
                return Ok((img, full));
            }
        }
    }
    Err("no usable preview inside this RAW file".into())
}

/// HEIC/HEIF/AVIF through libheif's command-line decoder (or FFmpeg), into a temporary PNG.
fn heif_decode(path: &Path) -> Result<(DynamicImage, Share), String> {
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
                .args(["-v", "error", "-y", "-threads", "1", "-i"])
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
    decode_budgeted(image::ImageReader::open(&tmp.0).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?)
}

/// Bytes of decoded pixels that may be in memory at once, across all threads, for images that
/// cannot be decoded at reduced size (PNG, TIFF, WebP, HEIC/AVIF, unusual JPEGs). One image bigger
/// than this still decodes, alone.
const PIXEL_BUDGET: u64 = 512 << 20;

static BUDGET_USED: Mutex<u64> = Mutex::new(0);
static BUDGET_FREED: Condvar = Condvar::new();

/// A share of [`PIXEL_BUDGET`], given back when dropped.
struct Share(u64);

impl Share {
    fn take(bytes: u64) -> Share {
        let mut used = BUDGET_USED.lock().unwrap_or_else(|e| e.into_inner());
        while *used > 0 && *used + bytes > PIXEL_BUDGET {
            used = BUDGET_FREED.wait(used).unwrap_or_else(|e| e.into_inner());
        }
        *used += bytes;
        Share(bytes)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        *BUDGET_USED.lock().unwrap_or_else(|e| e.into_inner()) -= self.0;
        BUDGET_FREED.notify_all();
    }
}

/// Full-size decode, after waiting for a share of the pixel budget the size of the image.
fn decode_budgeted<R: std::io::BufRead + std::io::Seek>(reader: image::ImageReader<R>) -> Result<(DynamicImage, Share), String> {
    let decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let share = Share::take(decoder.total_bytes());
    let img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    Ok((img, share))
}

/// A JPEG decoded at the smallest scale (1/8, 1/4, 1/2 or full) that still reaches `want` pixels
/// on at least one side; `want` 0 decodes full size. Returns the image and its full-size
/// dimensions. Fails on JPEGs it does not handle (CMYK, 16-bit), which the caller decodes another way.
fn jpeg_scaled<R: std::io::Read>(r: R, want: u32) -> Result<(DynamicImage, (u32, u32)), String> {
    let mut d = jpeg_decoder::Decoder::new(r);
    d.read_info().map_err(|e| e.to_string())?;
    let info = d.info().ok_or("no JPEG header")?;
    let full = (info.width as u32, info.height as u32);
    let (w, h) = if want > 0 {
        let side = want.min(u16::MAX as u32) as u16;
        let (w, h) = d.scale(side, side).map_err(|e| e.to_string())?;
        (w as u32, h as u32)
    } else {
        full
    };
    let px = d.decode().map_err(|e| e.to_string())?;
    let img = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, px).map(DynamicImage::ImageRgb8),
        jpeg_decoder::PixelFormat::L8 => image::GrayImage::from_raw(w, h, px).map(DynamicImage::ImageLuma8),
        _ => None,
    };
    img.map(|i| (i, full)).ok_or_else(|| "unsupported JPEG pixel format".to_string())
}

/// Decode with little memory: JPEGs and RAW previews at reduced scale (see [`jpeg_scaled`]),
/// anything else full size under the shared pixel budget. Returns the image, its full-size
/// dimensions, and the budget share to hold while the image is in memory.
fn load(path: &Path, want: u32) -> Result<(DynamicImage, (u32, u32), Option<Share>), String> {
    let ext = crate::category::ext_lower(path);
    if crate::category::is_raw(&ext) {
        return raw_preview_scaled(path, want).map(|(img, full)| (img, full, None));
    }
    let with_dims = |(img, share): (DynamicImage, Share)| {
        let d = img.dimensions();
        (img, d, Some(share))
    };
    if matches!(ext.as_str(), "heic" | "heif" | "hif" | "avif") {
        return heif_decode(path).map(with_dims);
    }
    let reader = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
    if reader.format() == Some(image::ImageFormat::Jpeg) {
        let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
        if let Ok((img, full)) = jpeg_scaled(BufReader::new(f), want) {
            return Ok((img, full, None));
        }
    }
    match decode_budgeted(reader) {
        Ok(x) => Ok(with_dims(x)),
        // Mislabelled HEIC/AVIF files are common (phones rename them .jpg).
        Err(e) => heif_decode(path).map(with_dims).map_err(|_| e),
    }
}

/// Decode any supported photo full size: built-in codecs, RAW previews, or libheif for HEIC/AVIF.
pub fn decode(path: &Path) -> Result<DynamicImage, String> {
    load(path, 0).map(|(img, _, _)| img)
}

/// Decode a photo for a small result (a fingerprint, a thumbnail) without holding a full-size
/// image: JPEGs and RAW previews decode at the smallest 1/2, 1/4 or 1/8 scale that still reaches
/// `want` pixels on at least one side, and other formats wait for a share of a pixel budget
/// shared by all threads, held while `shrink` runs. `shrink` gets the image and its full-size
/// dimensions; returns what `shrink` made and the full-size dimensions.
pub fn decode_small<T>(path: &Path, want: u32, shrink: impl FnOnce(DynamicImage, (u32, u32)) -> T) -> Result<(T, (u32, u32)), String> {
    let (img, full, _share) = load(path, want)?;
    Ok((shrink(img, full), full))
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
    // Shrink early: hashing only needs 32x32 (and the detail hash 64x64).
    let (img, (w0, h0)) = decode_small(path, 512, |img, (w0, h0)| if w0 > 512 || h0 > 512 { img.thumbnail(256, 256) } else { img })?;
    let img = orient(img, facts.orientation);
    let (w, h) = if facts.orientation >= 5 { (h0, w0) } else { (w0, h0) };
    let gray = img.to_luma8();
    let sharp = {
        let g = if gray.width() > 256 || gray.height() > 256 { image::imageops::thumbnail(&gray, 256, 256) } else { gray.clone() };
        sharpness(&g)
    };
    let (phash, dhash, up) = hashes(&gray);
    let mut turned = [(0, 0); 7];
    let mut detail = [up; 8];
    for (i, turn) in TURNS.into_iter().enumerate() {
        let (p, d, x) = hashes(&turn.apply(&gray));
        turned[i] = (p, d);
        detail[i + 1] = x;
    }
    let print = PhotoPrint { phash, dhash, width: w, height: h, turned, detail };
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
    let mut edges: Vec<(usize, usize, u8)> = Vec::new();
    let mut out = Vec::new();
    for (k, (_, p)) in items.iter().enumerate() {
        // As it is, then turned or mirrored each way: a match in any orientation counts.
        let ways = std::iter::once((p.phash, p.dhash, false)).chain(p.turned.iter().zip(TURNS).map(|(&(ph, dh), t)| (ph, dh, t.swaps_sides())));
        for (way, (phash, dhash, swapped)) in ways.enumerate() {
            out.clear();
            tree.query(phash, th.photo_phash, &mut out);
            for &j in &out {
                // Upright pairs are looked at once; turned ones from both sides (the relation is
                // not exactly symmetric), duplicates are merged by `star_clusters`.
                if j == k || (way == 0 && j < k) {
                    continue;
                }
                let q = &items[j].1;
                if blocked(items[k].0, items[j].0) || hamming(dhash, q.dhash) > th.photo_dhash || hamming_256(&p.detail[way], &q.detail[0]) > th.photo_detail {
                    continue;
                }
                // Aspect ratio must roughly agree (guards against crops of the same scene).
                let (pw, ph) = if swapped { (p.height, p.width) } else { (p.width, p.height) };
                let ra = pw as f32 / ph.max(1) as f32;
                let rb = q.width as f32 / q.height.max(1) as f32;
                if (ra - rb).abs() / ra.max(rb) > 0.05 {
                    continue;
                }
                let d = hamming(phash, q.phash);
                edges.push((k, j, (100.0 - d as f32 * 100.0 / 64.0).round() as u8));
            }
        }
    }
    // Every member must match its group's centre directly (no chains of near-misses).
    star_clusters(items.len(), &edges).into_iter().map(|(c, score)| (c.iter().map(|&k| items[k].0).collect(), score)).collect()
}

/// Higher is better: resolution first, then sharpness (picks the best frame of a burst).
pub fn quality_key(f: &FileEntry) -> u64 {
    let px = f.media.width.unwrap_or(0) as u64 * f.media.height.unwrap_or(0) as u64;
    let sharp = f.media.sharpness.unwrap_or(0.0).clamp(0.0, 65535.0) as u64;
    (px << 16) | sharp
}

#[cfg(test)]
mod turn_tests {
    use super::*;
    use image::{imageops, Rgb, RgbImage};

    /// A picture with no symmetry: a diagonal gradient, a bright block top-left and a bar.
    fn scene(seed: u32) -> RgbImage {
        RgbImage::from_fn(300, 200, |x, y| {
            let g = ((x * 3 + y * 2 + seed * 40) % 256) as u8;
            if x < 90 && y < 70 {
                Rgb([250, 250, 250])
            } else if (120..140).contains(&x) && y > 60 + seed * 30 {
                Rgb([10, 10, 10])
            } else {
                Rgb([g, g / 2, 255 - g])
            }
        })
    }

    #[test]
    fn mirrored_and_rotated_copies_match_unrelated_photos_do_not() {
        let d = tempfile::tempdir().unwrap();
        let orig = scene(0);
        let save = |name: &str, im: &RgbImage| {
            let p = d.path().join(name);
            im.save(&p).unwrap();
            fingerprint(&p).unwrap().0
        };
        let items = vec![
            (0, save("orig.png", &orig)),
            (1, save("mirror.png", &imageops::flip_horizontal(&orig))),
            (2, save("rot90.png", &imageops::rotate90(&orig))),
            (3, save("rot180.png", &imageops::rotate180(&orig))),
            (4, save("other.png", &imageops::rotate90(&scene(3)))),
        ];
        let groups = cluster(&items, &Thresholds::default());
        assert_eq!(groups.len(), 1, "{:?}", groups);
        let mut members = groups[0].0.clone();
        members.sort();
        assert_eq!(members, vec![0, 1, 2, 3]);
    }

    #[test]
    fn the_detail_hash_separates_photos_that_only_share_a_layout() {
        // Same pHash, dHash and size (as two filled-in copies of one form can have); only the
        // 256-bit detail hash differs, by 10 bits for one photo and by 68 for the other.
        let base = PhotoPrint { phash: 0xF0F0, dhash: 0x0F0F, width: 400, height: 300, turned: [(1, 1); 7], detail: [[0; 4]; 8] };
        let near = PhotoPrint { detail: [[0x3FF, 0, 0, 0]; 8], ..base };
        let far = PhotoPrint { detail: [[u64::MAX, 0xF, 0, 0]; 8], ..base };
        let th = Thresholds::default();
        assert_eq!(cluster(&[(0, base), (1, near)], &th).len(), 1, "a close copy is kept");
        assert!(cluster(&[(0, base), (1, far)], &th).is_empty(), "a same-layout photo is not a copy");
        // Loose strictness lets it through.
        assert_eq!(cluster(&[(0, base), (1, far)], &Thresholds { photo_detail: 70, ..Default::default() }).len(), 1);
    }

    #[test]
    fn print_round_trips_and_old_prints_are_refused() {
        let p = PhotoPrint { phash: 1, dhash: 2, width: 3, height: 4, turned: [(5, 6); 7], detail: [[7, 8, 9, 10]; 8] };
        let q = PhotoPrint::from_bytes(&p.to_bytes()).unwrap();
        assert_eq!((q.phash, q.dhash, q.width, q.height, q.turned, q.detail), (1, 2, 3, 4, [(5, 6); 7], [[7, 8, 9, 10]; 8]));
        // Prints cached by older versions (without turned or detail hashes) are recomputed.
        assert!(PhotoPrint::from_bytes(&p.to_bytes()[..24]).is_none());
        assert!(PhotoPrint::from_bytes(&p.to_bytes()[..136]).is_none());
    }
}

#[cfg(test)]
mod decode_tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn big_scene() -> RgbImage {
        RgbImage::from_fn(2400, 1600, |x, y| {
            if x < 700 && y < 500 {
                Rgb([245, 245, 245])
            } else {
                let g = ((x / 7 + y / 5) % 256) as u8;
                Rgb([g, 255 - g, (x / 10 % 256) as u8])
            }
        })
    }

    #[test]
    fn large_jpegs_decode_small_and_hash_like_full_size() {
        let dir = tempfile::tempdir().unwrap();
        let jpg = dir.path().join("big.jpg");
        let png = dir.path().join("big.png");
        let img = big_scene();
        img.save(&jpg).unwrap();
        img.save(&png).unwrap();

        // Scaled: the smallest of 1/8, 1/4, 1/2 that still reaches 512 on a side is 1/4.
        let (dims, full) = decode_small(&jpg, 512, |i, _| i.dimensions()).unwrap();
        assert_eq!(full, (2400, 1600));
        assert_eq!(dims, (600, 400));
        // Full size when nothing is asked for, and for formats without scaled decoding.
        assert_eq!(decode(&jpg).unwrap().dimensions(), (2400, 1600));
        let (dims, full) = decode_small(&png, 512, |i, _| i.dimensions()).unwrap();
        assert_eq!((dims, full), ((2400, 1600), (2400, 1600)));

        let (a, ma) = fingerprint(&jpg).unwrap();
        let (b, _) = fingerprint(&png).unwrap();
        assert_eq!((a.width, a.height, ma.width), (2400, 1600, Some(2400)));
        assert!(hamming(a.phash, b.phash) <= 4, "phash moved {}", hamming(a.phash, b.phash));
        assert!(hamming(a.dhash, b.dhash) <= 6, "dhash moved {}", hamming(a.dhash, b.dhash));
    }

    #[test]
    fn the_pixel_budget_lets_one_oversized_image_through_and_waits_otherwise() {
        let big = Share::take(PIXEL_BUDGET * 2);
        let waiter = std::thread::spawn(|| {
            let _s = Share::take(1);
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!waiter.is_finished(), "a second share must wait while the budget is overdrawn");
        drop(big);
        waiter.join().unwrap();
    }
}
