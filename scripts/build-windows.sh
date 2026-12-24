#!/usr/bin/env bash
# Build target/windows/Deduper-<version>-windows-x64-setup.exe and a portable .zip, in an MSYS2
# UCRT64 shell with gtk4, libadwaita, adwaita-icon-theme, nsis and zip installed; run
# `cargo build --release` first. Layout: bin\ (programs and DLLs), lib\, share\, the same as
# GTK's own install, so GTK finds its data next to the programs without settings.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd); cd "$REPO"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
PREFIX=${MINGW_PREFIX:-/ucrt64}
OUT=target/windows; rm -rf "$OUT"; mkdir -p "$OUT"
D="$OUT/Deduper"
mkdir -p "$D/bin" "$D/lib" "$D/share"

cp target/release/deduper-gtk.exe target/release/deduper.exe "$D/bin/"

# DLLs: everything the programs and the image loaders load from the MSYS2 prefix.
PIXVER=$(pkg-config --variable=gdk_pixbuf_binary_version gdk-pixbuf-2.0)
mkdir -p "$D/lib/gdk-pixbuf-2.0/$PIXVER"
cp -R "$PREFIX/lib/gdk-pixbuf-2.0/$PIXVER/loaders" "$D/lib/gdk-pixbuf-2.0/$PIXVER/"
# gdk-pixbuf on Windows reads loader paths relative to the install folder.
sed "s|$(cygpath -m "$PREFIX")/||g; s|$PREFIX/||g" "$PREFIX/lib/gdk-pixbuf-2.0/$PIXVER/loaders.cache" > "$D/lib/gdk-pixbuf-2.0/$PIXVER/loaders.cache"
for f in "$D"/bin/*.exe "$D"/lib/gdk-pixbuf-2.0/"$PIXVER"/loaders/*.dll; do
  ldd "$f" | awk '{print $3}' | grep -i "^$PREFIX/bin/" || true
done | sort -u | while read -r dll; do cp -n "$dll" "$D/bin/"; done

# Data: settings schemas, icons, locales.
mkdir -p "$D/share/glib-2.0/schemas"
cp "$PREFIX"/share/glib-2.0/schemas/org.gtk.gtk4.*.xml "$D/share/glib-2.0/schemas/" 2>/dev/null || true
glib-compile-schemas "$D/share/glib-2.0/schemas"
mkdir -p "$D/share/icons"
cp -R "$PREFIX/share/icons/Adwaita" "$PREFIX/share/icons/hicolor" "$D/share/icons/"
cp -R data/icons/hicolor/. "$D/share/icons/hicolor/"
gtk4-update-icon-cache -q -t "$D/share/icons/hicolor" 2>/dev/null || true
for po in po/*.po; do
  [ -f "$po" ] || continue
  lang=$(basename "$po" .po)
  mkdir -p "$D/share/locale/$lang/LC_MESSAGES"
  msgfmt -o "$D/share/locale/$lang/LC_MESSAGES/deduper.mo" "$po"
done
cp LICENSE "$D/LICENSE.txt"
python3 scripts/png2ico.py "$D/deduper.ico" data/icons/hicolor/{16x16,24x24,32x32,48x48,64x64,256x256}/apps/dev.deduper.Deduper.png

(cd "$OUT" && zip -qr "Deduper-$VERSION-windows-x64-portable.zip" Deduper)
makensis -V2 -DVERSION="$VERSION" -DSRC="$(cygpath -w "$REPO/$D")" -DOUT="$(cygpath -w "$REPO/$OUT/Deduper-$VERSION-windows-x64-setup.exe")" packaging/windows/deduper.nsi
ls -l "$OUT"
