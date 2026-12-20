//! Photo similarity: EXIF-rotated, downscaled pHash + dHash.
use super::hashing::{dhash_9x8, hamming, hamming_256, phash_256, phash_32, star_clusters, BkTree};
use crate::model::{MediaInfo, Thresholds};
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
    /// Hashes of the middle of the photo, upright, `INNER[i]` of each side kept: a copy cut down
    /// a little matches the original's 90% middle, and a watermark or caption near an edge is
    /// left out of both 75% middles.
    pub inner: [Hashes; 2],
    /// Width, height and hashes of the photo inside a flat border (a frame, padding), when it
    /// has one: a framed copy matches the photo, or another copy framed differently.
    pub framed: Option<(u32, u32, Hashes)>,
}

/// (pHash, dHash, detail hash) of one picture.
pub type Hashes = (u64, u64, [u64; 4]);

/// Share of each side kept in the `inner` hashes.
const INNER: [f32; 2] = [0.9, 0.75];

const PRINT_BYTES: usize = 24 + 7 * 16 + 8 * 32 + 2 * 48 + 8 + 48;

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
        let (fw, fh, f) = self.framed.unwrap_or((0, 0, (0, 0, [0; 4])));
        for (p, d, x) in self.inner.iter().chain([&f]) {
            for w in [*p, *d].iter().chain(x) {
                v.extend_from_slice(&w.to_le_bytes());
            }
        }
        v.extend_from_slice(&fw.to_le_bytes());
        v.extend_from_slice(&fh.to_le_bytes());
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
        let mut hashes = [(0, 0, [0u64; 4]); 3];
        for (i, (p, d, x)) in hashes.iter_mut().enumerate() {
            let o = 392 + i * 48;
            *p = u64_at(o)?;
            *d = u64_at(o + 8)?;
            for (j, w) in x.iter_mut().enumerate() {
                *w = u64_at(o + 16 + j * 8)?;
            }
        }
        let (fw, fh) = (u32::from_le_bytes(b[536..540].try_into().ok()?), u32::from_le_bytes(b[540..544].try_into().ok()?));
        let inner = [hashes[0], hashes[1]];
        let framed = (fw > 0).then_some((fw, fh, hashes[2]));
        Some(PhotoPrint {
            phash: u64_at(0)?,
            dhash: u64_at(8)?,
            width: u32::from_le_bytes(b[16..20].try_into().ok()?),
            height: u32::from_le_bytes(b[20..24].try_into().ok()?),
            turned,
            detail,
            inner,
            framed,
        })
    }
}

/// The part of `g` inside a flat border (a frame, a mat, padding added around a photo):
/// (left, top, width, height). A side gives up its lines of one even shade only when the picture
/// starts sharply after them, so a dark or plain edge of the photo itself (a night sky, a wall)
/// is kept; at most a quarter of each side goes. Padding added all round is as wide at the top
/// as at the bottom, and at the left as at the right: when all four sides start with lines of one
/// shade and one of them ends sharply, top and bottom lose the narrower one's width, and so do
/// left and right (a side that goes on further is the photo's own flat edge, one that fades in is
/// still padding). A photo with no such border keeps all of it.
fn inside_border(g: &image::GrayImage) -> (u32, u32, u32, u32) {
    let (w, h) = g.dimensions();
    if w < 32 || h < 32 {
        return (0, 0, w, h);
    }
    let px = |x: u32, y: u32| g.get_pixel(x, y).0[0] as i32;
    // How many of `max` lines, from the outside in, are within a few shades of the outermost one
    // (JPEG noise allowed for); whether a sharp change follows (in one of the next three lines, at
    // least a tenth of the pixels far from that shade); and the shade.
    let side = |line: &dyn Fn(u32, u32) -> i32, len: u32, max: u32| -> (u32, bool, i32) {
        let shade = (0..len).map(|i| line(0, i)).sum::<i32>() / len as i32;
        let mut n = 0;
        while n < max && (0..len).all(|i| (line(n, i) - shade).abs() <= 10) {
            n += 1;
        }
        let sharp = n < max && (n..(n + 3).min(max + 3)).any(|k| (0..len).filter(|&i| (line(k, i) - shade).abs() > 40).count() * 10 >= len as usize);
        (n, sharp, shade)
    };
    let top = side(&|k, i| px(i, k), w, h / 4);
    let bottom = side(&|k, i| px(i, h - 1 - k), w, h / 4);
    // Left and right between the flat lines at the top and bottom.
    let rows = h - top.0 - bottom.0;
    let left = side(&|k, i| px(k, top.0 + i), rows, w / 4);
    let right = side(&|k, i| px(w - 1 - k, top.0 + i), rows, w / 4);
    let sides = [top, bottom, left, right];
    let shades = sides.map(|(_, _, s)| s);
    let all_round = sides.iter().all(|&(n, _, _)| n >= 2)
        && sides.iter().any(|&(_, sharp, _)| sharp)
        && shades.iter().max().unwrap_or(&0) - shades.iter().min().unwrap_or(&0) <= 10;
    let [t, b, l, r] = if all_round {
        let (v, hz) = (top.0.min(bottom.0), left.0.min(right.0));
        [v, v, hz, hz]
    } else {
        sides.map(|(n, sharp, _)| if n >= 2 && sharp { n } else { 0 })
    };
    (l, t, w - l - r, h - t - b)
}

/// The middle `share` of each side of `g`.
fn middle(g: &image::GrayImage, share: f32) -> image::GrayImage {
    let (w, h) = g.dimensions();
    let (cw, ch) = (((w as f32 * share).round() as u32).max(1), ((h as f32 * share).round() as u32).max(1));
    image::imageops::crop_imm(g, (w - cw) / 2, (h - ch) / 2, cw, ch).to_image()
}

/// pHash, dHash and detail hash of a grey image (any size).
fn hashes(gray: &image::GrayImage) -> Hashes {
    hashes_with(gray).0
}

/// [`hashes`], and the 32x32 and 64x64 shrunk pictures they were made from.
fn hashes_with(gray: &image::GrayImage) -> (Hashes, image::GrayImage, image::GrayImage) {
    let small = image::imageops::resize(gray, 32, 32, FilterType::Triangle);
    let tiny = image::imageops::resize(gray, 9, 8, FilterType::Triangle);
    let mid = image::imageops::resize(gray, 64, 64, FilterType::Triangle);
    ((phash_32(small.as_raw()), dhash_9x8(tiny.as_raw()), phash_256(mid.as_raw())), small, mid)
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
    let ((phash, dhash, up), small, mid) = hashes_with(&gray);
    let inner = INNER.map(|share| hashes(&middle(&gray, share)));
    // What is inside a flat border, if there is one, with its size at full scale.
    let (bx, by, bw, bh) = inside_border(&gray);
    let (gw, gh) = gray.dimensions();
    let framed = ((bw, bh) != (gw, gh)).then(|| {
        let size = ((w as u64 * bw as u64 / gw as u64) as u32, (h as u64 * bh as u64 / gh as u64) as u32);
        (size.0.max(1), size.1.max(1), hashes(&image::imageops::crop_imm(&gray, bx, by, bw, bh).to_image()))
    });
    let mut turned = [(0, 0); 7];
    let mut detail = [up; 8];
    // Turning the shrunk pictures is turning the photo, for much less work; the dHash's 9x8
    // comes from the turned 64x64.
    for (i, turn) in TURNS.into_iter().enumerate() {
        let mid = turn.apply(&mid);
        let tiny = image::imageops::resize(&mid, 9, 8, FilterType::Triangle);
        turned[i] = (phash_32(turn.apply(&small).as_raw()), dhash_9x8(tiny.as_raw()));
        detail[i + 1] = phash_256(mid.as_raw());
    }
    let print = PhotoPrint { phash, dhash, width: w, height: h, turned, detail, inner, framed };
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
    // pHash trees: of whole photos, and of their middles (`INNER`).
    let mut whole = BkTree::new();
    let mut inner = [BkTree::new(), BkTree::new()];
    let mut framed = BkTree::new();
    for (k, (_, p)) in items.iter().enumerate() {
        whole.insert(p.phash, k);
        for (t, h) in inner.iter_mut().zip(&p.inner) {
            t.insert(h.0, k);
        }
        if let Some((_, _, h)) = p.framed {
            framed.insert(h.0, k);
        }
    }
    // The pHash distance when every hash of `a` and `b` is close enough, the detail hashes within
    // `detail` bits.
    let close_within = |a: &Hashes, b: &Hashes, detail: u32| {
        let d = hamming(a.0, b.0);
        (d <= th.photo_phash && hamming(a.1, b.1) <= th.photo_dhash && hamming_256(&a.2, &b.2) <= detail).then_some(d)
    };
    let close = |a: &Hashes, b: &Hashes| close_within(a, b, th.photo_detail);
    // Part of a picture against another picture or part must agree more closely in detail:
    // pictures made from one template (book covers of a series, slides) can share most of a
    // middle or of what is inside a frame and differ in a little detail. Two middles both leave
    // out the edges, where such pictures differ most (the band on a series' covers), so they can
    // be allowed a little more.
    let part_detail = th.photo_detail / 2;
    let middle_detail = th.photo_detail * 7 / 10;
    // Aspect ratio must roughly agree (guards against crops of the same scene).
    let same_shape = |(pw, ph): (u32, u32), (qw, qh): (u32, u32)| {
        let ra = pw as f32 / ph.max(1) as f32;
        let rb = qw as f32 / qh.max(1) as f32;
        (ra - rb).abs() / ra.max(rb) <= 0.05
    };
    let score = |d: u32| (100.0 - d as f32 * 100.0 / 64.0).round() as u8;
    let mut edges: Vec<(usize, usize, u8)> = Vec::new();
    let mut out = Vec::new();
    for (k, (_, p)) in items.iter().enumerate() {
        // As it is, then turned or mirrored each way: a match in any orientation counts.
        let ways = std::iter::once((p.phash, p.dhash, false)).chain(p.turned.iter().zip(TURNS).map(|(&(ph, dh), t)| (ph, dh, t.swaps_sides())));
        for (way, (phash, dhash, swapped)) in ways.enumerate() {
            out.clear();
            whole.query(phash, th.photo_phash, &mut out);
            for &j in &out {
                // Upright pairs are looked at once; turned ones from both sides (the relation is
                // not exactly symmetric), duplicates are merged by `star_clusters`.
                if j == k || (way == 0 && j < k) || blocked(items[k].0, items[j].0) {
                    continue;
                }
                let q = &items[j].1;
                let size = if swapped { (p.height, p.width) } else { (p.width, p.height) };
                if let Some(d) = close(&(phash, dhash, p.detail[way]), &(q.phash, q.dhash, q.detail[0])).filter(|_| same_shape(size, (q.width, q.height))) {
                    edges.push((k, j, score(d)));
                }
            }
        }
        // Upright only, each from both sides: the whole photo against another's middle (a copy cut
        // down a little), middle against middle (a mark or caption near an edge of either), and
        // the part inside a frame against another's whole photo or framed part.
        let me: Hashes = (p.phash, p.dhash, p.detail[0]);
        let size = (p.width, p.height);
        let mut ways: Vec<(Hashes, (u32, u32), &BkTree, fn(&PhotoPrint) -> Option<((u32, u32), Hashes)>, u32)> = vec![
            (me, size, &inner[0], |q| Some(((q.width, q.height), q.inner[0])), part_detail),
            (p.inner[1], size, &inner[1], |q| Some(((q.width, q.height), q.inner[1])), middle_detail),
        ];
        if let Some((fw, fh, f)) = p.framed {
            ways.push((f, (fw, fh), &whole, |q| Some(((q.width, q.height), (q.phash, q.dhash, q.detail[0]))), part_detail));
            ways.push((f, (fw, fh), &framed, |q| q.framed.map(|(w, h, x)| ((w, h), x)), part_detail));
        }
        for (mine, size, tree, theirs, limit) in ways {
            out.clear();
            tree.query(mine.0, th.photo_phash, &mut out);
            for &j in &out {
                if j == k || blocked(items[k].0, items[j].0) {
                    continue;
                }
                let Some((their_size, them)) = theirs(&items[j].1) else { continue };
                if let Some(d) = close_within(&mine, &them, limit).filter(|_| same_shape(size, their_size)) {
                    edges.push((k.min(j), k.max(j), score(d)));
                }
            }
        }
    }
    // Every member must match its group's centre directly (no chains of near-misses).
    star_clusters(items.len(), &edges).into_iter().map(|(c, score)| (c.iter().map(|&k| items[k].0).collect(), score)).collect()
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

    /// A photo-like picture: smooth shapes and texture all over, nothing flat at the edges.
    fn photo(seed: u32) -> RgbImage {
        RgbImage::from_fn(600, 400, |x, y| {
            let (fx, fy) = (x as f32, y as f32);
            let s = seed as f32;
            let v = 128.0
                + 60.0 * ((fx / (37.0 + s * 9.0)).sin() * (fy / (23.0 + s * 5.0)).cos())
                + 50.0 * (((fx - 300.0).hypot(fy - 200.0 + s * 40.0)) / (29.0 + s * 3.0)).sin();
            let v = v.clamp(0.0, 255.0) as u8;
            Rgb([v, v.wrapping_mul(3) / 2 + 20, 255 - v])
        })
    }

    #[test]
    fn cropped_padded_and_watermarked_copies_match_other_photos_do_not() {
        let d = tempfile::tempdir().unwrap();
        let save = |name: &str, im: &RgbImage| {
            let p = d.path().join(name);
            im.save(&p).unwrap();
            fingerprint(&p).unwrap().0
        };
        let orig = photo(0);
        let (w, h) = orig.dimensions();
        // 5% off each side.
        let crop = imageops::crop_imm(&orig, w / 20, h / 20, w - w / 10, h - h / 10).to_image();
        // A white border of 4% of the width.
        let b = w / 25;
        let mut pad = RgbImage::from_pixel(w + 2 * b, h + 2 * b, Rgb([255, 255, 255]));
        imageops::replace(&mut pad, &orig, b as i64, b as i64);
        // A white box in the bottom right corner.
        let mut mark = orig.clone();
        for y in h * 88 / 100..h * 97 / 100 {
            for x in w * 60 / 100..w * 98 / 100 {
                mark.put_pixel(x, y, Rgb([255, 255, 255]));
            }
        }
        let items = vec![
            (0, save("orig.png", &orig)),
            (1, save("crop.png", &crop)),
            (2, save("pad.png", &pad)),
            (3, save("mark.png", &mark)),
            (4, save("other.png", &photo(3))),
        ];
        let groups = cluster(&items, &Thresholds::default());
        assert_eq!(groups.len(), 1, "{:?}", groups);
        let mut members = groups[0].0.clone();
        members.sort();
        assert_eq!(members, vec![0, 1, 2, 3]);
    }

    #[test]
    fn only_a_flat_border_with_the_picture_starting_sharply_inside_is_trimmed() {
        let g = image::GrayImage::from_fn(200, 100, |x, y| {
            image::Luma([if !(10..190).contains(&x) || !(8..92).contains(&y) { 250 } else { ((x * 7 + y * 13) % 200) as u8 }])
        });
        assert_eq!(inside_border(&g), (10, 8, 180, 84));
        // Padding all round, inside which the photo's left edge fades in from near white: the left
        // side alone shows no sharp start and runs on into the photo, yet loses just the padding,
        // as wide as on the right.
        let faded = image::GrayImage::from_fn(200, 100, |x, y| {
            image::Luma([if !(10..190).contains(&x) || !(10..90).contains(&y) {
                250
            } else if x < 30 {
                248 - (x - 10) as u8 * 3
            } else {
                ((x * 7 + y * 13) % 200) as u8
            }])
        });
        assert_eq!(inside_border(&faded), (10, 10, 180, 80));
        // A dark sky fading into the picture is part of the photo.
        let sky = image::GrayImage::from_fn(200, 100, |x, y| image::Luma([if y < 30 { 5 + (y / 3) as u8 } else { ((x * 7 + y * 13) % 200) as u8 }]));
        assert_eq!(inside_border(&sky), (0, 0, 200, 100));
    }

    #[test]
    fn the_detail_hash_separates_photos_that_only_share_a_layout() {
        // Same pHash, dHash and size (as two filled-in copies of one form can have); only the
        // 256-bit detail hash differs, by 10 bits for one photo and by 68 for the other.
        // The middles differ the same way.
        let print = |detail: [u64; 4]| PhotoPrint {
            phash: 0xF0F0,
            dhash: 0x0F0F,
            width: 400,
            height: 300,
            turned: [(1, 1); 7],
            detail: [detail; 8],
            inner: [(0xF0F0, 0x0F0F, detail); 2],
            framed: None,
        };
        let (base, near, far) = (print([0; 4]), print([0x3FF, 0, 0, 0]), print([u64::MAX, 0xF, 0, 0]));
        let th = Thresholds::default();
        assert_eq!(cluster(&[(0, base), (1, near)], &th).len(), 1, "a close copy is kept");
        assert!(cluster(&[(0, base), (1, far)], &th).is_empty(), "a same-layout photo is not a copy");
        // Loose strictness lets it through.
        assert_eq!(cluster(&[(0, base), (1, far)], &Thresholds { photo_detail: 70, ..Default::default() }).len(), 1);
    }

    #[test]
    fn print_round_trips_and_old_prints_are_refused() {
        let inner = [(11, 12, [13, 14, 15, 16]), (17, 18, [19, 20, 21, 22])];
        let mut p = PhotoPrint { phash: 1, dhash: 2, width: 3, height: 4, turned: [(5, 6); 7], detail: [[7, 8, 9, 10]; 8], inner, framed: None };
        let q = PhotoPrint::from_bytes(&p.to_bytes()).unwrap();
        assert_eq!((q.phash, q.dhash, q.width, q.height, q.turned, q.detail, q.inner, q.framed), (1, 2, 3, 4, [(5, 6); 7], [[7, 8, 9, 10]; 8], inner, None));
        p.framed = Some((23, 24, (25, 26, [27, 28, 29, 30])));
        assert_eq!(PhotoPrint::from_bytes(&p.to_bytes()).unwrap().framed, p.framed);
        // Prints cached by older versions (without turned or detail hashes) are recomputed.
        assert!(PhotoPrint::from_bytes(&p.to_bytes()[..24]).is_none());
        assert!(PhotoPrint::from_bytes(&p.to_bytes()[..136]).is_none());
        assert!(PhotoPrint::from_bytes(&p.to_bytes()[..392]).is_none());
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
