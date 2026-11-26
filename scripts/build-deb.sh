#!/usr/bin/env bash
# Build target/deb/deduper_<version>_<arch>.deb from the release binaries.
# Usage: scripts/build-deb.sh   (run `cargo build --release` first, or let `make deb` do it)
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd); cd "$REPO"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(dpkg --print-architecture)
PKG=deduper
# Set DEB_MAINTAINER="Name <email>" for a published build.
MAINT=${DEB_MAINTAINER:-Deduper Maintainers <maintainers@deduper.invalid>}
STAGE=$(mktemp -d)/${PKG}_${VERSION}_${ARCH}
OUT=target/deb; mkdir -p "$OUT"

install -Dm755 target/release/deduper      "$STAGE/usr/bin/deduper"
install -Dm755 target/release/deduper-gtk  "$STAGE/usr/bin/deduper-gtk"
strip --strip-unneeded "$STAGE/usr/bin/deduper" "$STAGE/usr/bin/deduper-gtk"
install -Dm644 data/dev.deduper.Deduper.desktop      "$STAGE/usr/share/applications/dev.deduper.Deduper.desktop"
install -Dm644 data/dev.deduper.Deduper.metainfo.xml "$STAGE/usr/share/metainfo/dev.deduper.Deduper.metainfo.xml"
install -Dm644 data/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg \
  "$STAGE/usr/share/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg"
install -Dm644 data/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg \
  "$STAGE/usr/share/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg"
for size in 16 24 32 48 64 128 256 512; do
  install -Dm644 "data/icons/hicolor/${size}x${size}/apps/dev.deduper.Deduper.png" \
    "$STAGE/usr/share/icons/hicolor/${size}x${size}/apps/dev.deduper.Deduper.png"
done
DOC="$STAGE/usr/share/doc/$PKG"
install -Dm644 README.md "$DOC/README.md"
cat > "$DOC/copyright" <<COPY
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: Deduper
Files: *
Copyright: 2026 Deduper contributors
License: MIT or Apache-2.0
$(sed 's/^$/./; s/^/ /' LICENSE)
COPY
printf '%s (%s) unstable; urgency=medium\n\n  * Release %s.\n\n -- %s  %s\n' \
  "$PKG" "$VERSION" "$VERSION" "$MAINT" "$(date -R)" | gzip -9n > "$DOC/changelog.gz"

# Shared-library dependencies (libgtk-4-1, libadwaita-1-0, libc6, ...) with correct minimum versions.
mkdir -p "$STAGE/DEBIAN" "$STAGE/debian"
printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$PKG" "$PKG" > "$STAGE/debian/control"
SHLIBS=$(cd "$STAGE" && dpkg-shlibdeps -O usr/bin/deduper usr/bin/deduper-gtk 2>/dev/null | sed 's/^shlibs:Depends=//')
rm -rf "$STAGE/debian"

# Helper tools for similar matching are hard dependencies so apt always installs them:
#   fpcalc (music), ffmpeg/ffprobe (video + previews), pdftotext (PDF text), librsvg2-common (SVG icons).
SIZE=$(du -sk --exclude=DEBIAN "$STAGE" | cut -f1)
cat > "$STAGE/DEBIAN/control" <<CTRL
Package: $PKG
Version: $VERSION
Architecture: $ARCH
Maintainer: $MAINT
Installed-Size: $SIZE
Depends: $SHLIBS, libchromaprint-tools, ffmpeg, poppler-utils, librsvg2-common
Section: utils
Priority: optional
Description: careful duplicate file finder for documents, photos, music and video
 Deduper finds exact copies of any file plus look-alike photos, songs,
 videos, documents and ebooks, then moves the extras to a dupes-found
 folder, the Trash, or deletes them. Protected folders are never changed,
 every group keeps at least one copy, and every move can be undone.
 .
 Includes the desktop app (deduper-gtk) and the command line tool (deduper).
CTRL
cat > "$STAGE/DEBIAN/postinst" <<'POST'
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
  command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t /usr/share/icons/hicolor || true
  command -v update-desktop-database >/dev/null && update-desktop-database -q /usr/share/applications || true
fi
POST
cp "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"
sed -i 's/"\$1" = "configure"/"$1" = "remove" ] || [ "$1" = "purge"/' "$STAGE/DEBIAN/postrm"
chmod 755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"
(cd "$STAGE" && find usr -type f -exec md5sum {} + > DEBIAN/md5sums)
find "$STAGE" -type d -exec chmod 755 {} +

dpkg-deb --root-owner-group --build "$STAGE" "$OUT/${PKG}_${VERSION}_${ARCH}.deb" >/dev/null
echo "$OUT/${PKG}_${VERSION}_${ARCH}.deb"
