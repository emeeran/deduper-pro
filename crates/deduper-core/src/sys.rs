//! The few calls that differ between operating systems: scheduling priority, memory pressure,
//! read-ahead hints, file system syncs and copy-on-write clones. Each has a Linux (and Android)
//! version, a macOS version and a fallback that does nothing.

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

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", windows)))]
pub fn lower_priority() {}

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

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", windows)))]
pub fn memory_state() -> Option<(u64, u64, f32)> {
    None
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

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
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

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub fn clone_into(_from: &Path, _to: &Path) -> std::io::Result<File> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "copy-on-write clones are not supported here"))
}

/// Text for a failed clone: names the file systems that support them on this system.
pub const CLONE_FILE_SYSTEMS: &str = if cfg!(target_os = "macos") { "APFS" } else { "btrfs, XFS or bcachefs" };
