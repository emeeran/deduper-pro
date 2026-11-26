//! XDG locations used by Deduper.
use std::path::PathBuf;

fn env_dir(var: &str, fallback: &str) -> Option<PathBuf> {
    if let Some(v) = std::env::var_os(var) {
        let p = PathBuf::from(v);
        if p.is_absolute() {
            return Some(p);
        }
    }
    home().map(|h| h.join(fallback))
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn cache_db() -> Option<PathBuf> {
    env_dir("XDG_CACHE_HOME", ".cache").map(|d| d.join("deduper").join("fingerprints.db"))
}

pub fn journal_db() -> Option<PathBuf> {
    env_dir("XDG_DATA_HOME", ".local/share").map(|d| d.join("deduper").join("journal.db"))
}

pub fn data_home() -> Option<PathBuf> {
    env_dir("XDG_DATA_HOME", ".local/share")
}

pub fn default_dupes_dir() -> PathBuf {
    home().unwrap_or_else(|| PathBuf::from("/tmp")).join("dupes-found")
}

/// Device id of `path`, or of its nearest existing ancestor (for folders not created yet).
pub fn device_of(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    path.ancestors().find_map(|p| std::fs::metadata(p).ok()).map(|m| m.dev())
}

/// The mount point that holds `path`: the highest ancestor still on the same device.
pub fn mount_root(path: &std::path::Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    let Some(dev) = device_of(path) else { return PathBuf::from("/") };
    let mut top = path.ancestors().find(|p| std::fs::metadata(p).is_ok()).unwrap_or(std::path::Path::new("/")).to_path_buf();
    while let Some(parent) = top.parent() {
        if std::fs::metadata(parent).map(|m| m.dev() != dev).unwrap_or(true) {
            break;
        }
        top = parent.to_path_buf();
    }
    top
}

/// Whether we could create files at `path` (checks the nearest existing ancestor).
pub fn writable(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(existing) = path.ancestors().find(|p| p.exists()) else { return false };
    let Ok(c) = std::ffi::CString::new(existing.as_os_str().as_bytes()) else { return false };
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// Days after which moved duplicates are offered for permanent emptying.
/// `DEDUPER_STALE_DAYS` overrides it (used by the tests).
pub fn stale_days() -> i64 {
    std::env::var("DEDUPER_STALE_DAYS").ok().and_then(|v| v.parse().ok()).unwrap_or(30)
}

pub fn config_dir() -> Option<PathBuf> {
    env_dir("XDG_CONFIG_HOME", ".config").map(|d| d.join("deduper"))
}
