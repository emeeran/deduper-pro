use gtk::gio;
use gtk::glib::prelude::*;
use gtk::prelude::*;
use std::path::Path;

pub fn fmt_time_ns(ns: i64) -> String {
    fmt_time_s(ns.div_euclid(1_000_000_000))
}

pub fn fmt_time_s(secs: i64) -> String {
    match gtk::glib::DateTime::from_unix_local(secs) {
        Ok(dt) => dt.format("%Y-%m-%d %H:%M").map(|s| s.to_string()).unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// Show the file in the file manager (falls back to opening its folder).
pub fn reveal(path: &Path) {
    if deduper_core::cloud::is_cloud_path(path) {
        return;
    }
    // Finder and Explorer select the file themselves when asked on the command line.
    #[cfg(target_os = "macos")]
    if std::process::Command::new("open").arg("-R").arg(path).spawn().is_ok() {
        return;
    }
    #[cfg(windows)]
    {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path);
        if std::process::Command::new("explorer").arg(arg).spawn().is_ok() {
            return;
        }
    }
    let uri = gio::File::for_path(path).uri();
    let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE);
    if let Ok(conn) = conn {
        let args = (vec![uri.to_string()], String::new()).to_variant();
        let r = conn.call_sync(
            Some("org.freedesktop.FileManager1"),
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1",
            "ShowItems",
            Some(&args),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        );
        if r.is_ok() {
            return;
        }
    }
    if let Some(dir) = path.parent() {
        let _ = gio::AppInfo::launch_default_for_uri(&gio::File::for_path(dir).uri(), gio::AppLaunchContext::NONE);
    }
}

pub fn open(path: &Path) {
    if deduper_core::cloud::is_cloud_path(path) {
        return;
    }
    let _ = gio::AppInfo::launch_default_for_uri(&gio::File::for_path(path).uri(), gio::AppLaunchContext::NONE);
}

pub fn home_relative(p: &Path) -> String {
    if let Some(h) = deduper_core::paths::home() {
        if let Ok(r) = p.strip_prefix(&h) {
            return if r.as_os_str().is_empty() { "~".into() } else { format!("~/{}", r.display()) };
        }
    }
    p.display().to_string()
}
