//! Optional external helpers (Chromaprint's fpcalc, FFmpeg, pdftotext). Found on PATH at runtime,
//! so the core binary stays small and the features light up when the tools exist.
use std::path::PathBuf;
use std::sync::OnceLock;

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

pub fn fpcalc() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| which("fpcalc")).as_ref()
}
pub fn ffmpeg() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| which("ffmpeg")).as_ref()
}
pub fn ffprobe() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| which("ffprobe")).as_ref()
}
pub fn pdftotext() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| which("pdftotext")).as_ref()
}
pub fn heif_convert() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| which("heif-dec").or_else(|| which("heif-convert"))).as_ref()
}
pub fn rclone() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| std::env::var_os("DEDUPER_RCLONE").map(PathBuf::from).or_else(|| which("rclone"))).as_ref()
}
pub fn notify_send() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| which("notify-send")).as_ref()
}

/// A unique temporary file path in the user cache (or /tmp), removed when dropped.
pub struct TempPath(pub PathBuf);
impl TempPath {
    pub fn new(ext: &str) -> TempPath {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = crate::paths::cache_db().and_then(|p| p.parent().map(|d| d.join("tmp"))).unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&dir);
        TempPath(dir.join(format!("d{}-{}.{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed), ext)))
    }
}
impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
