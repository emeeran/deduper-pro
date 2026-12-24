#!/usr/bin/env bash
# Build target/macos/Deduper-<version>-<arch>.dmg: Deduper.app with GTK, libadwaita and their
# libraries and data inside, and the `deduper` command line tool in Contents/MacOS.
# Needs Homebrew's gtk4, libadwaita, adwaita-icon-theme and dylibbundler; run
# `cargo build --release` first. The app is signed ad hoc only (not notarised).
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd); cd "$REPO"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(uname -m)
BREW=$(brew --prefix)
OUT=target/macos; rm -rf "$OUT"; mkdir -p "$OUT"
APP="$OUT/Deduper.app"
C="$APP/Contents"
mkdir -p "$C/MacOS" "$C/Resources/share" "$C/Frameworks" "$C/Resources/lib"

install -m755 target/release/deduper-gtk target/release/deduper "$C/MacOS/"

# Libraries: every non-system dylib the programs load, copied into Frameworks and relinked.
dylibbundler -of -b -cd -ns -x "$C/MacOS/deduper-gtk" -x "$C/MacOS/deduper" \
  -d "$C/Frameworks" -p @executable_path/../Frameworks/ -s "$BREW/lib"

# Image loaders (SVG icons and photo formats GTK reads through gdk-pixbuf).
PIX=$(pkg-config --variable=gdk_pixbuf_moduledir gdk-pixbuf-2.0)
PIXVER=$(pkg-config --variable=gdk_pixbuf_binary_version gdk-pixbuf-2.0)
LOADERS="$C/Resources/lib/gdk-pixbuf-2.0/$PIXVER/loaders"
mkdir -p "$LOADERS"
cp "$PIX"/*.so "$LOADERS/"
# The cache lists loaders by absolute path; the launcher fills in where the app is. Made from
# Homebrew's own copies: the bundled ones load only inside the app.
GDK_PIXBUF_MODULEDIR="$PIX" gdk-pixbuf-query-loaders \
  | sed -E "s|^\"[^\"]*/([^/\"]+\.so)\"|\"@CONTENTS@/Resources/lib/gdk-pixbuf-2.0/$PIXVER/loaders/\1\"|" > "$C/Resources/lib/loaders.cache.in"
grep -q '^"@CONTENTS@.*svg' "$C/Resources/lib/loaders.cache.in"
args=(); for f in "$LOADERS"/*.so; do args+=(-x "$f"); done
dylibbundler -of -b -cd -ns "${args[@]}" -d "$C/Frameworks" -p @executable_path/../Frameworks/ -s "$BREW/lib"
# A loader built as a library still carries its Homebrew path as its own name.
for f in "$LOADERS"/*.so; do install_name_tool -id "@executable_path/../Resources/lib/gdk-pixbuf-2.0/$PIXVER/loaders/$(basename "$f")" "$f"; done
# A library that had several search paths now has the same one several times, which macOS refuses.
RPATH=@executable_path/../Frameworks/
for f in "$LOADERS"/*.so "$C"/Frameworks/*.dylib "$C"/MacOS/deduper*; do
  while [ "$(otool -l "$f" | grep -c "path $RPATH ")" -gt 1 ]; do install_name_tool -delete_rpath "$RPATH" "$f"; done
done

# Data: settings schemas, icon themes, locales.
mkdir -p "$C/Resources/share/glib-2.0/schemas"
cp "$BREW"/share/glib-2.0/schemas/org.gtk.gtk4.*.xml "$C/Resources/share/glib-2.0/schemas/" 2>/dev/null || true
glib-compile-schemas "$C/Resources/share/glib-2.0/schemas"
mkdir -p "$C/Resources/share/icons"
# Homebrew's are links into its own folders: copy the files they lead to (-L).
cp -RL "$BREW/share/icons/Adwaita" "$BREW/share/icons/hicolor" "$C/Resources/share/icons/"
cp -R data/icons/hicolor/. "$C/Resources/share/icons/hicolor/"
gtk4-update-icon-cache -q -t "$C/Resources/share/icons/hicolor" 2>/dev/null || true
if [ -d po ]; then
  for po in po/*.po; do
    [ -f "$po" ] || continue
    lang=$(basename "$po" .po)
    mkdir -p "$C/Resources/share/locale/$lang/LC_MESSAGES"
    msgfmt -o "$C/Resources/share/locale/$lang/LC_MESSAGES/deduper.mo" "$po"
  done
fi

# Launcher (not "Deduper": the file system ignores case, and `deduper` is the CLI): point GTK at the bundled data, then start the app.
cat > "$C/MacOS/deduper-app" <<'LAUNCH'
#!/bin/sh
C=$(cd "$(dirname "$0")/.." && pwd)
R="$C/Resources"
CACHE="$HOME/Library/Caches/deduper"; mkdir -p "$CACHE"
sed "s|@CONTENTS@|$C|g" "$R/lib/loaders.cache.in" > "$CACHE/loaders.cache"
export GDK_PIXBUF_MODULE_FILE="$CACHE/loaders.cache"
export XDG_DATA_DIRS="$R/share"
export GSETTINGS_SCHEMA_DIR="$R/share/glib-2.0/schemas"
export GTK_PATH="$R/lib/gtk-4.0"
export PATH="$C/MacOS:/opt/homebrew/bin:/usr/local/bin:$PATH"
exec "$C/MacOS/deduper-gtk" "$@"
LAUNCH
chmod 755 "$C/MacOS/deduper-app"

# Icon.
ICONSET=$(mktemp -d)/Deduper.iconset; mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  cp "data/icons/hicolor/${s}x${s}/apps/dev.deduper.Deduper.png" "$ICONSET/icon_${s}x${s}.png"
  d=$((s * 2))
  [ -f "data/icons/hicolor/${d}x${d}/apps/dev.deduper.Deduper.png" ] && cp "data/icons/hicolor/${d}x${d}/apps/dev.deduper.Deduper.png" "$ICONSET/icon_${s}x${s}@2x.png"
done
iconutil -c icns -o "$C/Resources/Deduper.icns" "$ICONSET"

cat > "$C/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Deduper</string>
  <key>CFBundleDisplayName</key><string>Deduper</string>
  <key>CFBundleIdentifier</key><string>dev.deduper.Deduper</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>deduper-app</string>
  <key>CFBundleIconFile</key><string>Deduper</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
</dict>
</plist>
PLIST

# Nothing in the app may be a link that leads nowhere.
BROKEN=$(find "$C" -type l ! -exec test -e {} \; -print)
if [ -n "$BROKEN" ]; then echo "Broken links in the app:"; echo "$BROKEN" | head; exit 1; fi

# Relinking broke the libraries' signatures; Apple silicon runs only signed code.
# (--deep leaves out the loaders in Resources.)
codesign --force --sign - "$LOADERS"/*.so
codesign --force --deep --sign - "$APP"

DMG="$OUT/Deduper-$VERSION-macos-$ARCH.dmg"
STAGE=$(mktemp -d)
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "Deduper $VERSION" -srcfolder "$STAGE" -ov -format UDZO "$DMG"
echo "$DMG"
