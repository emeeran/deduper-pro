//! Bundles the app icons into a GResource so the app shows its own icon even when not installed.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("icons.gresource");
    println!("cargo:rerun-if-changed={}", data.join("icons.gresource.xml").display());
    println!("cargo:rerun-if-changed={}", data.join("icons").display());
    let ok = Command::new("glib-compile-resources")
        .arg(format!("--sourcedir={}", data.join("icons").display()))
        .arg(format!("--target={}", out.display()))
        .arg(data.join("icons.gresource.xml"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        // Without the tool the app falls back to the installed icon theme.
        println!("cargo:warning=glib-compile-resources not found; icons will come from the installed theme only");
        std::fs::write(&out, b"").unwrap();
    }
}
