//! The few calls that differ between operating systems: scheduling priority, memory pressure,
//! read-ahead hints, file system syncs and copy-on-write clones. Each has a Linux (and Android)
//! version, a macOS version and a Windows version (which does nothing where Windows has no such call).

use std::fs::File;
use std::path::Path;

/// Run the calling thread only on spare CPU and disk time. Tools it starts (ffmpeg, fpcalc,
/// pdftotext) inherit this. Errors are ignored.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn lower_priority() {
    // Idle CPU scheduling (falling back to nice 10) and the idle I/O class.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 10);
        let param: libc::sched_param = std::mem::zeroed();
        libc::sched_setscheduler(0, libc::SCHED_IDLE, &param);
        // ioprio_set(IOPRIO_WHO_PROCESS, tid, IOPRIO_PRIO_VALUE(IOPRIO_CLASS_IDLE, 0))
        const IOPRIO_CLASS_IDLE: libc::c_long = 3;
        const IOPRIO_CLASS_SHIFT: libc::c_long = 13;
        libc::syscall(libc::SYS_ioprio_set, 1 as libc::c_long, tid as libc::c_long, IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT);
    }
}

#[cfg(target_os = "macos")]
pub fn lower_priority() {
    // The background quality of service: low CPU priority and throttled disk reads, the class
    // macOS gives Time Machine and Spotlight.
    extern "C" {
        fn pthread_set_qos_class_self_np(qos: u32, relative: libc::c_int) -> libc::c_int;
        fn setiopolicy_np(iotype: libc::c_int, scope: libc::c_int, policy: libc::c_int) -> libc::c_int;
    }
    const QOS_CLASS_BACKGROUND: u32 = 0x09;
    const IOPOL_TYPE_DISK: libc::c_int = 0;
    const IOPOL_SCOPE_THREAD: libc::c_int = 1;
    const IOPOL_THROTTLE: libc::c_int = 3;
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0);
        setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, IOPOL_THROTTLE);
    }
}

#[cfg(windows)]
pub fn lower_priority() {
    // Background mode: lowest CPU priority and very low disk and memory priority.
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    }
    const THREAD_MODE_BACKGROUND_BEGIN: i32 = 0x0001_0000;
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

/// Memory state: (available, total) in kB, and the share of the last 10 s in which every task was
/// stalled waiting for memory (Linux PSI "full avg10", in percent; 0 where it is not reported).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn memory_state() -> Option<(u64, u64, f32)> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| info.lines().find_map(|l| l.strip_prefix(name)?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok());
    let (avail, total) = (field("MemAvailable:")?, field("MemTotal:")?);
    let stall = std::fs::read_to_string("/proc/pressure/memory")
        .ok()
        .and_then(|p| p.lines().find(|l| l.starts_with("full"))?.split_whitespace().find_map(|w| w.strip_prefix("avg10=")?.parse().ok()))
        .unwrap_or(0.0);
    Some((avail, total, stall))
}

#[cfg(target_os = "macos")]
pub fn memory_state() -> Option<(u64, u64, f32)> {
    fn sysctl<T: Default>(name: &str) -> Option<T> {
        let c = std::ffi::CString::new(name).ok()?;
        let mut v = T::default();
        let mut len = std::mem::size_of::<T>();
        let r = unsafe { libc::sysctlbyname(c.as_ptr(), &mut v as *mut T as *mut libc::c_void, &mut len, std::ptr::null_mut(), 0) };
        (r == 0).then_some(v)
    }
    let total = sysctl::<u64>("hw.memsize")? / 1024;
    // The share of memory the kernel considers free for use, in percent.
    let level = sysctl::<u32>("kern.memorystatus_level")? as u64;
    Some((total * level.min(100) / 100, total, 0.0))
}

#[cfg(windows)]
pub fn memory_state() -> Option<(u64, u64, f32)> {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(buf: *mut MemoryStatusEx) -> i32;
    }
    let mut m: MemoryStatusEx = unsafe { std::mem::zeroed() };
    m.length = std::mem::size_of::<MemoryStatusEx>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some((m.avail_phys / 1024, m.total_phys / 1024, 0.0))
}

/// How a file is about to be read, so the system reads ahead (or not) and caches accordingly.
#[derive(Clone, Copy)]
pub enum Advice {
    /// A few small pieces: no read-ahead.
    Samples,
    /// Start to end.
    Sequential,
    /// Done with it: drop it from the page cache.
    Done,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn advise(f: &File, advice: Advice) {
    use std::os::unix::io::AsRawFd;
    let a = match advice {
        Advice::Samples => libc::POSIX_FADV_RANDOM,
        Advice::Sequential => libc::POSIX_FADV_SEQUENTIAL,
        Advice::Done => libc::POSIX_FADV_DONTNEED,
    };
    unsafe {
        libc::posix_fadvise(f.as_raw_fd(), 0, 0, a);
    }
}

#[cfg(target_os = "macos")]
pub fn advise(f: &File, advice: Advice) {
    use std::os::unix::io::AsRawFd;
    let ahead = match advice {
        Advice::Samples => 0,
        Advice::Sequential => 1,
        Advice::Done => return,
    };
    unsafe {
        libc::fcntl(f.as_raw_fd(), libc::F_RDAHEAD, ahead);
    }
}

#[cfg(windows)]
pub fn advise(_f: &File, _advice: Advice) {}

/// Flush the whole file system holding `dir` in one call; false where that is not possible (the
/// caller then syncs file by file).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn sync_file_system(dir: &Path) -> bool {
    use std::os::unix::io::AsRawFd;
    File::open(dir).map(|d| unsafe { libc::syncfs(d.as_raw_fd()) } == 0).unwrap_or(false)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn sync_file_system(_dir: &Path) -> bool {
    false
}

/// Make `to` (new and empty) a copy-on-write clone of `from`. Linux FICLONE (btrfs, XFS,
/// bcachefs); on macOS `clonefile` (APFS), which creates `to` itself.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn clone_into(from: &Path, to: &Path) -> std::io::Result<File> {
    use std::os::unix::io::AsRawFd;
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let src = File::open(from)?;
    let dst = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    // SAFETY: both descriptors are open for the duration of the call.
    if unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE as _, src.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(dst)
}

#[cfg(target_os = "macos")]
pub fn clone_into(from: &Path, to: &Path) -> std::io::Result<File> {
    use std::os::unix::ffi::OsStrExt;
    let (a, b) = (std::ffi::CString::new(from.as_os_str().as_bytes())?, std::ffi::CString::new(to.as_os_str().as_bytes())?);
    const CLONE_NOFOLLOW: u32 = 1;
    if unsafe { libc::clonefile(a.as_ptr(), b.as_ptr(), CLONE_NOFOLLOW) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    std::fs::OpenOptions::new().write(true).open(to)
}

#[cfg(windows)]
pub fn clone_into(_from: &Path, _to: &Path) -> std::io::Result<File> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "copy-on-write clones are not supported here"))
}

/// Text for a failed clone: names the file systems that support them on this system.
pub const CLONE_FILE_SYSTEMS: &str = if cfg!(target_os = "macos") { "APFS" } else { "btrfs, XFS or bcachefs" };

/// Rename without ever replacing something at `to`, even if another program puts it there at the
/// last moment. Where the system or file system cannot promise that, `to` is checked just before.
pub fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let (a, b) = (std::ffi::CString::new(from.as_os_str().as_bytes())?, std::ffi::CString::new(to.as_os_str().as_bytes())?);
        // SAFETY: two valid C strings, alive for the call.
        #[cfg(target_os = "linux")]
        let r = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) };
        #[cfg(target_os = "macos")]
        let r = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) };
        if r == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)) {
            return Err(e);
        }
    }
    match to.symlink_metadata() {
        Ok(_) => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", to.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::rename(from, to),
        // Unknown is not free.
        Err(e) => Err(e),
    }
}

/// File facts that only Unix keeps in its metadata, with stand-ins elsewhere.
pub trait MetaExt {
    /// Modification time in nanoseconds since 1970.
    fn mtime_ns(&self) -> i64;
    /// Status change time in nanoseconds (Windows has none: the modification time).
    fn ctime_ns(&self) -> i64;
    /// Unix mode bits (Windows: 0o644, or 0o444 when read-only, with the file type).
    fn unix_mode(&self) -> u32;
    /// Hard links to the file (Windows: 1).
    fn links(&self) -> u64;
    /// 512-byte blocks allocated (0 for a cloud placeholder whose data is not on this machine).
    fn allocated_blocks(&self) -> u64;
}

#[cfg(unix)]
impl MetaExt for std::fs::Metadata {
    fn mtime_ns(&self) -> i64 {
        use std::os::unix::fs::MetadataExt;
        self.mtime() * 1_000_000_000 + self.mtime_nsec()
    }
    fn ctime_ns(&self) -> i64 {
        use std::os::unix::fs::MetadataExt;
        self.ctime() * 1_000_000_000 + self.ctime_nsec()
    }
    fn unix_mode(&self) -> u32 {
        use std::os::unix::fs::MetadataExt;
        self.mode()
    }
    fn links(&self) -> u64 {
        use std::os::unix::fs::MetadataExt;
        self.nlink()
    }
    fn allocated_blocks(&self) -> u64 {
        use std::os::unix::fs::MetadataExt;
        self.blocks()
    }
}

#[cfg(windows)]
impl MetaExt for std::fs::Metadata {
    fn mtime_ns(&self) -> i64 {
        self.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos() as i64).unwrap_or(0)
    }
    fn ctime_ns(&self) -> i64 {
        self.mtime_ns()
    }
    fn unix_mode(&self) -> u32 {
        let kind = if self.is_dir() { 0o040_000 } else { 0o100_000 };
        kind | if self.permissions().readonly() { 0o444 } else { 0o644 }
    }
    fn links(&self) -> u64 {
        1
    }
    fn allocated_blocks(&self) -> u64 {
        use std::os::windows::fs::MetadataExt;
        // Offline, or recalled from the cloud on open or on access (OneDrive placeholders).
        const NOT_HERE: u32 = 0x1000 | 0x40000 | 0x0040_0000;
        if self.file_attributes() & NOT_HERE != 0 {
            return 0;
        }
        self.len().div_ceil(512)
    }
}

/// The (device, inode) pair that identifies a file. Windows gives neither without opening the
/// file, so there the device is the drive (`C:` or the network share) and the inode a hash of the
/// path: copies are never mistaken for one file, but hard links are not recognised.
#[cfg(unix)]
pub fn file_id(md: &std::fs::Metadata, _path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (md.dev(), md.ino())
}

#[cfg(windows)]
pub fn file_id(_md: &std::fs::Metadata, path: &Path) -> (u64, u64) {
    (drive_id(path), xxhash_rust::xxh3::xxh3_64(path.to_string_lossy().to_lowercase().as_bytes()) | 1)
}

/// Identity of a folder, to stop at a folder seen before when following links.
#[cfg(unix)]
pub fn dir_id(md: &std::fs::Metadata, path: &Path) -> (u64, u64) {
    file_id(md, path)
}

#[cfg(windows)]
pub fn dir_id(md: &std::fs::Metadata, path: &Path) -> (u64, u64) {
    file_id(md, &canonical(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// `fs::canonicalize`, without the `\\?\` prefix Windows puts before every such path (which
/// people would see in the results, and which some programs cannot open).
pub fn canonical(path: &Path) -> std::io::Result<std::path::PathBuf> {
    let p = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Ok(std::path::PathBuf::from(format!(r"\\{}", rest)));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            if rest.as_bytes().get(1) == Some(&b':') {
                return Ok(std::path::PathBuf::from(rest));
            }
        }
    }
    Ok(p)
}

/// The device a path is on; see `file_id`.
pub fn device(md: &std::fs::Metadata, path: &Path) -> u64 {
    file_id(md, path).0
}

#[cfg(windows)]
fn drive_id(path: &Path) -> u64 {
    match path.components().next() {
        Some(std::path::Component::Prefix(p)) => xxhash_rust::xxh3::xxh3_64(p.as_os_str().to_string_lossy().to_uppercase().as_bytes()),
        _ => 0,
    }
}

/// Local time of a Unix time: (year, month 1-12, day, hour, minute, second).
pub fn local_time(secs: i64) -> (i32, u32, u32, u32, u32, u32) {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both calls read the time value and write only into our zeroed struct.
    #[cfg(unix)]
    let ok = !unsafe { libc::localtime_r(&t, &mut tm) }.is_null();
    #[cfg(windows)]
    let ok = unsafe { libc::localtime_s(&mut tm, &t) } == 0;
    if !ok {
        return (1970, 1, 1, 0, 0, 0);
    }
    (tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32)
}

/// Reads into `buf` at `offset` without moving the file position (Windows moves it; no caller
/// relies on the position).
pub fn read_at(f: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        f.read_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        f.seek_read(buf, offset)
    }
}

/// Set a file's permissions from Unix mode bits (Windows: only read-only).
pub fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(windows)]
    {
        let mut p = std::fs::metadata(path)?.permissions();
        p.set_readonly(mode & 0o200 == 0);
        std::fs::set_permissions(path, p)
    }
}

/// A symbolic link at `link` to the file `target` (Windows: needs Developer Mode or admin rights).
pub fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(target, link);
}

/// Free and total bytes on the file system holding `path` (an existing path).
#[cfg(unix)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid C string and a zeroed struct for the call to fill.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64 * st.f_frsize as u64, st.f_blocks as u64 * st.f_frsize as u64))
}

#[cfg(windows)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated wide string and three out values.
    (unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) } != 0).then_some((avail, total))
}

/// Whether this user may create files in the existing folder `dir`.
pub fn can_write(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    }
    #[cfg(windows)]
    {
        std::fs::metadata(dir).map(|m| !m.permissions().readonly()).unwrap_or(false)
    }
}
