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
