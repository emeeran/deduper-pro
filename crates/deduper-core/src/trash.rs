//! Moving files to the system's trash in its own format, so the file manager can list and restore
//! them and Deduper's Undo knows where each one went:
//! - Linux and other Unix: the freedesktop Trash (`files/` and a `.trashinfo` per file),
//! - macOS: the Finder's `~/.Trash` (or `.Trashes/$uid` on other volumes),
//! - Windows: the Recycle Bin (`$Recycle.Bin\<user SID>\`, a `$R` file and its `$I` record).
use std::fs;
use std::path::{Path, PathBuf};

/// Move a file to the trash; returns the path of the trashed file.
pub fn trash_file(src: &Path) -> std::io::Result<PathBuf> {
    let slot = reserve(src)?;
    if let Some(info) = &slot.info {
        sync_info(info)?;
    }
    slot.fill(src)
}

/// A name taken in the trash: its record (`.trashinfo`, `$I`) is written, not yet synced, and
/// `dst` is where the file goes. The record is the reservation, so names never collide. macOS
/// keeps no record: the name is held in `TAKEN` until the file is in.
pub(crate) struct Slot {
    pub(crate) info: Option<PathBuf>,
    pub(crate) dst: PathBuf,
}

/// Trash names reserved by this process and not yet filled (macOS).
static TAKEN: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

impl Slot {
    /// Move the file in; on failure the reservation is released. Never replaces a file another
    /// program put in the trash under this name.
    pub(crate) fn fill(self, src: &Path) -> std::io::Result<PathBuf> {
        match crate::sys::rename_new(src, &self.dst) {
            Ok(()) => {
                self.untake();
                Ok(self.dst)
            }
            Err(e) => {
                self.release();
                Err(e)
            }
        }
    }

    pub(crate) fn release(self) {
        if let Some(info) = &self.info {
            let _ = fs::remove_file(info);
        }
        self.untake();
    }

    fn untake(&self) {
        if self.info.is_none() {
            TAKEN.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p != &self.dst);
        }
    }
}

/// Windows only syncs files open for writing.
fn sync_info(info: &Path) -> std::io::Result<()> {
    fs::OpenOptions::new().write(true).open(info)?.sync_all()
}

/// Make freshly written records durable: one file system sync per trash drive instead of an fsync
/// per file (falls back to per-file fsync where that fails).
pub(crate) fn sync_infos(slots: &[&Slot]) {
    let mut dirs: Vec<&Path> = slots.iter().filter_map(|s| s.info.as_deref()?.parent()).collect();
    dirs.sort();
    dirs.dedup();
    for dir in dirs {
        if !crate::sys::sync_file_system(dir) {
            for info in slots.iter().filter_map(|s| s.info.as_deref()).filter(|i| i.parent() == Some(dir)) {
                let _ = sync_info(info);
            }
        }
    }
}

/// Remove the record reserved for `src` at `dst` when the file never got there.
pub(crate) fn release_orphan_info(src: &Path, dst: &Path) {
    if dst.symlink_metadata().is_ok() {
        return;
    }
    if let Some(info) = info_for(dst) {
        if info_is_for(&info, src) {
            let _ = fs::remove_file(info);
        }
    }
}

/// A file trashed from `src`, found by inode among the trashed files in `dir`.
#[cfg(unix)]
fn find_by_inode(dir: &Path, src: &Path, ino: u64) -> Option<PathBuf> {
    use std::os::unix::fs::DirEntryExt;
    let name = src.file_name()?.to_string_lossy().into_owned();
    let numbered = format!("{}.", name);
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (n == name || n.starts_with(&numbered)) && e.ino() == ino
        })
        .map(|e| e.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_taken_after_it_was_reserved_is_not_overwritten() {
        let t = tempfile::tempdir().unwrap();
        let (src, dst) = (t.path().join("a"), t.path().join("trashed"));
        fs::write(&src, "mine").unwrap();
        fs::write(&dst, "another program's").unwrap();
        let e = Slot { info: None, dst: dst.clone() }.fill(&src).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&dst).unwrap(), "another program's");
        assert_eq!(fs::read_to_string(&src).unwrap(), "mine");
    }
}

// ---------------------------------------------------------------------------------------------
// freedesktop Trash (Linux and other Unix systems)

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use super::Slot;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    /// Find (or create) the freedesktop trash for a path: home trash on the same filesystem,
    /// otherwise `$topdir/.Trash-$uid` on the file's own volume.
    pub fn trash_dir_for(src: &Path) -> std::io::Result<PathBuf> {
        let dev = fs::symlink_metadata(src)?.dev();
        let home_trash = crate::paths::data_home().map(|d| d.join("Trash"));
        if let Some(ht) = &home_trash {
            let _ = fs::create_dir_all(ht.join("files"));
            let _ = fs::create_dir_all(ht.join("info"));
            if fs::metadata(ht).map(|m| m.dev() == dev).unwrap_or(false) {
                return Ok(ht.clone());
            }
        }
        let top = crate::paths::mount_root(src.parent().unwrap_or(Path::new("/")));
        let t = top.join(format!(".Trash-{}", unsafe { libc::getuid() }));
        fs::create_dir_all(t.join("files"))?;
        fs::create_dir_all(t.join("info"))?;
        Ok(t)
    }

    fn url_encode_path(p: &Path) -> String {
        let mut s = String::new();
        for b in p.to_string_lossy().as_bytes() {
            match *b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => s.push(*b as char),
                _ => s.push_str(&format!("%{:02X}", b)),
            }
        }
        s
    }

    pub fn reserve(src: &Path) -> std::io::Result<Slot> {
        let trash = trash_dir_for(src)?;
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let (y, mo, d, h, mi, s) = crate::sys::local_time(secs);
        let mut i = 0;
        loop {
            let candidate = if i == 0 { name.clone() } else { format!("{}.{}", name, i) };
            let info = trash.join("info").join(format!("{}.trashinfo", candidate));
            // A trashed file that lost its record still has its name.
            if trash.join("files").join(&candidate).symlink_metadata().is_ok() {
                i += 1;
                continue;
            }
            match fs::OpenOptions::new().write(true).create_new(true).open(&info) {
                Ok(mut f) => {
                    let date = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", y, mo, d, h, mi, s);
                    if let Err(e) = writeln!(f, "[Trash Info]\nPath={}\nDeletionDate={}", url_encode_path(src), date) {
                        let _ = fs::remove_file(&info);
                        return Err(e);
                    }
                    return Ok(Slot { info: Some(info), dst: trash.join("files").join(&candidate) });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => i += 1,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn info_for(trashed: &Path) -> Option<PathBuf> {
        let name = trashed.file_name()?.to_string_lossy().into_owned();
        Some(trashed.parent()?.parent()?.join("info").join(format!("{}.trashinfo", name)))
    }

    pub fn info_is_for(info: &Path, src: &Path) -> bool {
        fs::read_to_string(info).map(|t| t.lines().any(|l| l == format!("Path={}", url_encode_path(src)))).unwrap_or(false)
    }

    pub fn find(src: &Path, ino: u64) -> Option<PathBuf> {
        super::find_by_inode(&trash_dir_for(src.parent()?).ok()?.join("files"), src, ino)
    }
}

// ---------------------------------------------------------------------------------------------
// macOS Finder Trash

#[cfg(target_os = "macos")]
mod imp {
    use super::{Slot, TAKEN};
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    /// The Finder's Trash for a path: `~/.Trash` for the home drive, otherwise `.Trashes/$uid` at
    /// the top of the file's own volume. Finder lists both; files moved in by hand carry no "Put
    /// Back" record, so Deduper's own Undo is the way to restore them.
    pub fn trash_dir_for(src: &Path) -> std::io::Result<PathBuf> {
        let dev = fs::symlink_metadata(src)?.dev();
        if let Some(home) = crate::paths::home() {
            let t = home.join(".Trash");
            if fs::metadata(&home).map(|m| m.dev() == dev).unwrap_or(false) {
                fs::create_dir_all(&t)?;
                return Ok(t);
            }
        }
        let t = crate::paths::mount_root(src).join(".Trashes").join(unsafe { libc::getuid() }.to_string());
        fs::create_dir_all(&t)?;
        Ok(t)
    }

    pub fn reserve(src: &Path) -> std::io::Result<Slot> {
        let trash = trash_dir_for(src)?;
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0.. {
            let dst = trash.join(if i == 0 { name.clone() } else { format!("{}.{}", name, i) });
            if dst.symlink_metadata().is_err() && !taken.contains(&dst) {
                taken.push(dst.clone());
                return Ok(Slot { info: None, dst });
            }
        }
        unreachable!()
    }

    pub fn info_for(_trashed: &Path) -> Option<PathBuf> {
        None
    }

    pub fn info_is_for(_info: &Path, _src: &Path) -> bool {
        false
    }

    pub fn find(src: &Path, ino: u64) -> Option<PathBuf> {
        super::find_by_inode(&trash_dir_for(src.parent()?).ok()?, src, ino)
    }
}

// ---------------------------------------------------------------------------------------------
// Windows Recycle Bin

#[cfg(windows)]
mod imp {
    use super::Slot;
    use std::fs;
    use std::io::Write;
    use std::path::{Component, Path, PathBuf};

    /// The current user's security identifier as text ("S-1-5-21-..."), which names their folder
    /// in each drive's Recycle Bin.
    fn user_sid() -> std::io::Result<String> {
        use std::ffi::c_void;
        #[link(name = "advapi32")]
        extern "system" {
            fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
            fn GetTokenInformation(token: isize, class: i32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
            fn ConvertSidToStringSidW(sid: *mut c_void, out: *mut *mut u16) -> i32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn CloseHandle(h: isize) -> i32;
            fn LocalFree(p: *mut c_void) -> *mut c_void;
        }
        const TOKEN_QUERY: u32 = 0x0008;
        const TOKEN_USER: i32 = 1;
        // SAFETY: standard Win32 calls; every buffer is sized as the calls report, and the token
        // and the SID string are released.
        unsafe {
            let mut token = 0isize;
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut len = 0u32;
            GetTokenInformation(token, TOKEN_USER, std::ptr::null_mut(), 0, &mut len);
            // u64s keep the buffer aligned for the pointer at its start.
            let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
            let ok = GetTokenInformation(token, TOKEN_USER, buf.as_mut_ptr() as *mut c_void, len, &mut len);
            CloseHandle(token);
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // TOKEN_USER starts with SID_AND_ATTRIBUTES, which starts with the SID pointer.
            let sid = *(buf.as_ptr() as *const *mut c_void);
            let mut text: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text as *mut c_void);
            Ok(s)
        }
    }

    pub fn trash_dir_for(src: &Path) -> std::io::Result<PathBuf> {
        static SID: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
        let sid = SID.get_or_init(|| user_sid().map_err(|e| e.to_string())).clone().map_err(std::io::Error::other)?;
        let drive = match src.components().next() {
            Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)) => {
                PathBuf::from(format!("{}\\", p.as_os_str().to_string_lossy()))
            }
            _ => return Err(std::io::Error::other("network folders have no Recycle Bin; move the files instead")),
        };
        let t = drive.join("$Recycle.Bin").join(sid);
        fs::create_dir_all(&t)?;
        Ok(t)
    }

    pub fn reserve(src: &Path) -> std::io::Result<Slot> {
        use std::os::windows::ffi::OsStrExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let trash = trash_dir_for(src)?;
        let ext = src.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let size = fs::symlink_metadata(src).map(|m| m.len()).unwrap_or(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        // FILETIME: 100 ns steps since 1601.
        let filetime = now.as_nanos() as i64 / 100 + 116_444_736_000_000_000;
        let wide: Vec<u16> = src.as_os_str().encode_wide().chain([0]).collect();
        loop {
            // Six letters and digits, as Explorer names them.
            const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
            let mut h = xxhash_rust::xxh3::xxh3_64(format!("{}{}{}", src.display(), now.as_nanos(), N.fetch_add(1, Ordering::Relaxed)).as_bytes());
            let id: String = (0..6)
                .map(|_| {
                    let c = ABC[(h % 36) as usize] as char;
                    h /= 36;
                    c
                })
                .collect();
            let info = trash.join(format!("$I{}{}", id, ext));
            match fs::OpenOptions::new().write(true).create_new(true).open(&info) {
                Ok(mut f) => {
                    // $I format version 2: version, size, deletion time, path length, path.
                    let mut rec = Vec::with_capacity(28 + wide.len() * 2);
                    rec.extend_from_slice(&2i64.to_le_bytes());
                    rec.extend_from_slice(&size.to_le_bytes());
                    rec.extend_from_slice(&filetime.to_le_bytes());
                    rec.extend_from_slice(&(wide.len() as u32).to_le_bytes());
                    rec.extend(wide.iter().flat_map(|c| c.to_le_bytes()));
                    if let Err(e) = f.write_all(&rec) {
                        let _ = fs::remove_file(&info);
                        return Err(e);
                    }
                    return Ok(Slot { info: Some(info), dst: trash.join(format!("$R{}{}", id, ext)) });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn info_for(trashed: &Path) -> Option<PathBuf> {
        let name = trashed.file_name()?.to_string_lossy().into_owned();
        Some(trashed.parent()?.join(format!("$I{}", name.strip_prefix("$R")?)))
    }

    /// The original path a `$I` record names.
    fn original(info: &Path) -> Option<PathBuf> {
        let b = fs::read(info).ok()?;
        let n = u32::from_le_bytes(b.get(24..28)?.try_into().ok()?) as usize;
        let wide: Vec<u16> = b.get(28..28 + n * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
        Some(PathBuf::from(String::from_utf16_lossy(&wide)))
    }

    pub fn info_is_for(info: &Path, src: &Path) -> bool {
        original(info).is_some_and(|p| p == src)
    }

    pub fn find(src: &Path, _ino: u64) -> Option<PathBuf> {
        let trash = trash_dir_for(src).ok()?;
        fs::read_dir(&trash).ok()?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("$I")).filter(|e| info_is_for(&e.path(), src)).find_map(
            |e| {
                let r = trash.join(format!("$R{}", e.file_name().to_string_lossy().strip_prefix("$I")?));
                r.symlink_metadata().is_ok().then_some(r)
            },
        )
    }
}

use imp::info_is_for;
pub(crate) use imp::{find, info_for, reserve};
