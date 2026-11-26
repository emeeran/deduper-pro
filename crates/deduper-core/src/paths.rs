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
