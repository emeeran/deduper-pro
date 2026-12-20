//! Optional external helpers (Chromaprint's fpcalc, FFmpeg, pdftotext). Found on PATH at runtime,
//! so the core binary stays small and the features light up when the tools exist.
use std::path::PathBuf;
use std::sync::OnceLock;

/// A helper's path: next to Deduper's own program first (an app bundle or installer may ship
/// them there), then PATH, then the package managers' folders, which an app started from the
/// Finder does not have on its PATH.
fn which(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) { format!("{}.exe", name) } else { name.to_string() };
    let own = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf()));
    let path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    let extra: &[&str] = if cfg!(target_os = "macos") { &["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] } else { &[] };
    own.into_iter().chain(path).chain(extra.iter().map(PathBuf::from)).map(|d| d.join(&file)).find(|p| p.is_file())
}

/// A helper's path, looked up on PATH once, on first use.
macro_rules! tool {
    ($name:ident, $find:expr) => {
        pub fn $name() -> Option<&'static PathBuf> {
            static P: OnceLock<Option<PathBuf>> = OnceLock::new();
            P.get_or_init(|| $find).as_ref()
        }
    };
}
tool!(fpcalc, which("fpcalc"));
tool!(ffmpeg, which("ffmpeg"));
tool!(ffprobe, which("ffprobe"));
tool!(pdftotext, which("pdftotext"));
tool!(heif_convert, which("heif-dec").or_else(|| which("heif-convert")));
tool!(rclone, std::env::var_os("DEDUPER_RCLONE").map(PathBuf::from).or_else(|| which("rclone")));
tool!(notify_send, which("notify-send"));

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
