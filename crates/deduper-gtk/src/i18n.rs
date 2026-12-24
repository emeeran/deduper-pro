//! Translations through the C library's gettext (no extra dependency). Strings wrapped in `tr()`
//! are extracted to po/deduper.pot by scripts/update-po.sh; compiled catalogs are looked up in
//! <prefix>/share/locale next to the binary, or /usr/share/locale.
use std::ffi::{CStr, CString};
use std::os::raw::c_char;

const DOMAIN: &str = "deduper";

// glibc has gettext built in; elsewhere it is libintl, which GTK already depends on.
#[cfg_attr(not(target_os = "linux"), link(name = "intl"))]
extern "C" {
    fn gettext(msgid: *const c_char) -> *mut c_char;
    fn bindtextdomain(domain: *const c_char, dir: *const c_char) -> *mut c_char;
    fn bind_textdomain_codeset(domain: *const c_char, codeset: *const c_char) -> *mut c_char;
    fn textdomain(domain: *const c_char) -> *mut c_char;
}

pub fn init() {
    let dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().and_then(|b| b.parent()).map(|p| p.join("share/locale")))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| "/usr/share/locale".into());
    let (Ok(domain), Ok(dir), Ok(utf8)) = (CString::new(DOMAIN), CString::new(dir.to_string_lossy().as_bytes()), CString::new("UTF-8")) else { return };
    // SAFETY: plain C calls with valid NUL-terminated strings; the C library copies them.
    unsafe {
        bindtextdomain(domain.as_ptr(), dir.as_ptr());
        bind_textdomain_codeset(domain.as_ptr(), utf8.as_ptr());
        textdomain(domain.as_ptr());
    }
}

/// The translation of `s` in the user's language, or `s` itself.
pub fn tr(s: &str) -> String {
    let Ok(c) = CString::new(s) else { return s.to_string() };
    // SAFETY: gettext returns either its argument or a pointer into a loaded catalog, both valid
    // NUL-terminated strings for the duration of this call; we copy it out immediately.
    unsafe {
        let p = gettext(c.as_ptr());
        if p.is_null() {
            return s.to_string();
        }
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// Marks a string for extraction without translating it here (translate later with `tr`).
pub const fn n_(s: &'static str) -> &'static str {
    s
}
