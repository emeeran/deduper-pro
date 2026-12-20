//! Where Deduper keeps its files, and what kind of drive a path is on. Linux uses the XDG
//! folders; macOS uses ~/Library; Windows uses %LOCALAPPDATA% and %APPDATA%. The XDG variables
//! override the defaults everywhere (the tests rely on that).
use std::path::Path;
use std::path::PathBuf;

/// Default folders under the home folder: (cache, data, config).
#[cfg(target_os = "macos")]
const DEFAULTS: (&str, &str, &str) = ("Library/Caches", "Library/Application Support", "Library/Application Support");
#[cfg(windows)]
const DEFAULTS: (&str, &str, &str) = ("AppData/Local", "AppData/Local", "AppData/Roaming");
#[cfg(not(any(target_os = "macos", windows)))]
const DEFAULTS: (&str, &str, &str) = (".cache", ".local/share", ".config");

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
    #[cfg(windows)]
    if let Some(h) = std::env::var_os("USERPROFILE") {
        return Some(PathBuf::from(h));
    }
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn cache_db() -> Option<PathBuf> {
    env_dir("XDG_CACHE_HOME", DEFAULTS.0).map(|d| d.join("deduper").join("fingerprints.db"))
}

pub fn journal_db() -> Option<PathBuf> {
    data_home().map(|d| d.join("deduper").join("journal.db"))
}

pub fn data_home() -> Option<PathBuf> {
    env_dir("XDG_DATA_HOME", DEFAULTS.1)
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
    env_dir("XDG_CONFIG_HOME", DEFAULTS.2).map(|d| d.join("deduper"))
}

/// What kind of storage a path lives on; decides read order and parallelism.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Ssd,
    Hdd,
    Network,
    Unknown,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn drive_kind(path: &Path) -> DriveKind {
    use std::os::unix::fs::MetadataExt;
    let mut p = path.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            return DriveKind::Unknown;
        }
    }
    // Network and FUSE file systems by statfs magic.
    if let Ok(c) = std::ffi::CString::new(p.as_os_str().to_string_lossy().as_bytes()) {
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut st) } == 0 {
            let t = st.f_type as u64;
            const NFS: u64 = 0x6969;
            const SMB: u64 = 0x517B;
            const SMB2: u64 = 0xFE53_4D42;
            const CIFS: u64 = 0xFF53_4D42;
            const FUSE: u64 = 0x6573_5546;
            const CEPH: u64 = 0x00C3_6400;
            const AFS: u64 = 0x5346_414F;
            if matches!(t, NFS | SMB | SMB2 | CIFS | CEPH | AFS) {
                return DriveKind::Network;
            }
            // FUSE over a disk of this machine (fuseblk: ntfs-3g, exfat-fuse) has a block device
            // and is judged by that disk below; other FUSE file systems (sshfs, rclone) are remote.
            if t == FUSE && !std::fs::metadata(&p).is_ok_and(|m| block_device_dir(m.dev()).exists()) {
                return DriveKind::Network;
            }
        }
    }
    let Ok(md) = std::fs::metadata(&p) else { return DriveKind::Unknown };
    let dev = md.dev();
    // /sys/dev/block/MAJ:MIN is the partition; its queue lives on the parent disk.
    let base = block_device_dir(dev);
    for q in [base.join("queue/rotational"), base.join("../queue/rotational")] {
        if let Ok(v) = std::fs::read_to_string(&q) {
            return if v.trim() == "1" { DriveKind::Hdd } else { DriveKind::Ssd };
        }
    }
    DriveKind::Unknown
}

#[cfg(any(target_os = "linux", target_os = "android"))]
/// The sysfs directory of the block device behind a file system's device number (missing for
/// file systems with no disk of their own).
fn block_device_dir(dev: u64) -> PathBuf {
    PathBuf::from(format!("/sys/dev/block/{}:{}", libc::major(dev), libc::minor(dev)))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn statfs_type(path: &Path) -> Option<u64> {
    let mut p = path.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            return None;
        }
    }
    let c = std::ffi::CString::new(p.as_os_str().to_string_lossy().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid NUL-terminated path and a zeroed out-struct of the right type.
    (unsafe { libc::statfs(c.as_ptr(), &mut st) } == 0).then_some(st.f_type as u64)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
/// "btrfs" or "ZFS" when the path is on a file system that commonly keeps snapshots.
pub fn snapshot_fs(path: &Path) -> Option<&'static str> {
    match statfs_type(path)? {
        0x9123_683E => Some("btrfs"),
        0x2FC1_2FC1 => Some("ZFS"),
        0xCA45_1A4E => Some("bcachefs"),
        _ => None,
    }
}

/// Free and total bytes on the file system holding `path`.
pub fn free_space(path: &Path) -> Option<(u64, u64)> {
    let mut p = path.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            return None;
        }
    }
    let c = std::ffi::CString::new(p.as_os_str().to_string_lossy().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64 * st.f_frsize as u64, st.f_blocks as u64 * st.f_frsize as u64))
}

/// Folder that holds permanently deleted files for a few seconds, so the delete can be undone.
pub fn staging_dir() -> PathBuf {
    data_home().map(|d| d.join("deduper/pending-delete")).unwrap_or_else(|| std::env::temp_dir().join("deduper-pending-delete"))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
/// Physical byte offset of a file's first extent (FIEMAP), for reading spinning disks in order.
pub fn physical_offset(path: &Path) -> Option<u64> {
    use std::os::unix::io::AsRawFd;
    #[repr(C)]
    struct FiemapExtent {
        fe_logical: u64,
        fe_physical: u64,
        fe_length: u64,
        fe_reserved64: [u64; 2],
        fe_flags: u32,
        fe_reserved: [u32; 3],
    }
    #[repr(C)]
    struct Fiemap {
        fm_start: u64,
        fm_length: u64,
        fm_flags: u32,
        fm_mapped_extents: u32,
        fm_extent_count: u32,
        fm_reserved: u32,
        fm_extents: [FiemapExtent; 1],
    }
    const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
    let f = std::fs::File::open(path).ok()?;
    let mut m: Fiemap = unsafe { std::mem::zeroed() };
    m.fm_length = u64::MAX;
    m.fm_extent_count = 1;
    let r = unsafe { libc::ioctl(f.as_raw_fd(), FS_IOC_FIEMAP as _, &mut m as *mut Fiemap) };
    if r == 0 && m.fm_mapped_extents >= 1 {
        Some(m.fm_extents[0].fe_physical)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
pub fn drive_kind(path: &Path) -> DriveKind {
    // Network file systems by name; macOS gives no simple way to tell spinning disks apart.
    let Some(p) = path.ancestors().find(|p| p.exists()) else { return DriveKind::Unknown };
    let Ok(c) = std::ffi::CString::new(p.as_os_str().to_string_lossy().as_bytes()) else { return DriveKind::Unknown };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return DriveKind::Unknown;
    }
    let name: String = st.f_fstypename.iter().take_while(|&&b| b != 0).map(|&b| b as u8 as char).collect();
    match name.as_str() {
        "smbfs" | "nfs" | "afpfs" | "webdav" | "ftp" | "macfuse" | "osxfuse" => DriveKind::Network,
        _ => DriveKind::Unknown,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub fn drive_kind(_path: &Path) -> DriveKind {
    DriveKind::Unknown
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn snapshot_fs(_path: &Path) -> Option<&'static str> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn physical_offset(_path: &Path) -> Option<u64> {
    None
}
