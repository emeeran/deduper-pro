#!/usr/bin/env bash
# Install the release build into a staging root with a /usr layout (shared by the deb and rpm builds).
# Usage: scripts/stage.sh STAGE_DIR
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd); cd "$REPO"
STAGE=$1
install -Dm755 target/release/deduper      "$STAGE/usr/bin/deduper"
install -Dm755 target/release/deduper-gtk  "$STAGE/usr/bin/deduper-gtk"
strip --strip-unneeded "$STAGE/usr/bin/deduper" "$STAGE/usr/bin/deduper-gtk"
install -Dm644 data/dev.deduper.Deduper.desktop      "$STAGE/usr/share/applications/dev.deduper.Deduper.desktop"
install -Dm644 data/dev.deduper.Deduper.service      "$STAGE/usr/share/dbus-1/services/dev.deduper.Deduper.service"
install -Dm644 data/dev.deduper.Deduper.metainfo.xml "$STAGE/usr/share/metainfo/dev.deduper.Deduper.metainfo.xml"
install -Dm644 data/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg \
  "$STAGE/usr/share/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg"
install -Dm644 data/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg \
  "$STAGE/usr/share/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg"
for size in 16 24 32 48 64 128 256 512; do
  install -Dm644 "data/icons/hicolor/${size}x${size}/apps/dev.deduper.Deduper.png" \
    "$STAGE/usr/share/icons/hicolor/${size}x${size}/apps/dev.deduper.Deduper.png"
done
# Weekly check (user timer, off until enabled in Preferences or with systemctl --user enable).
install -Dm644 data/systemd/deduper-check.service "$STAGE/usr/lib/systemd/user/deduper-check.service"
install -Dm644 data/systemd/deduper-check.timer   "$STAGE/usr/lib/systemd/user/deduper-check.timer"
# File manager integration: Files (needs python3-nautilus), Dolphin, Nemo.
install -Dm644 data/filemanager/deduper-nautilus.py "$STAGE/usr/share/nautilus-python/extensions/deduper-nautilus.py"
install -Dm755 data/filemanager/dev.deduper.Deduper.servicemenu.desktop "$STAGE/usr/share/kio/servicemenus/dev.deduper.Deduper.desktop"
install -Dm644 data/filemanager/deduper.nemo_action "$STAGE/usr/share/nemo/actions/deduper.nemo_action"
# Shell completions and manual page.
mkdir -p "$STAGE/usr/share/bash-completion/completions" "$STAGE/usr/share/zsh/vendor-completions" "$STAGE/usr/share/fish/vendor_completions.d"
target/release/deduper completions bash > "$STAGE/usr/share/bash-completion/completions/deduper"
target/release/deduper completions zsh  > "$STAGE/usr/share/zsh/vendor-completions/_deduper"
target/release/deduper completions fish > "$STAGE/usr/share/fish/vendor_completions.d/deduper.fish"
install -Dm644 data/man/deduper.1 "$STAGE/usr/share/man/man1/deduper.1"
gzip -9n "$STAGE/usr/share/man/man1/deduper.1"
# Translations, when any exist (po/*.po).
for po in po/*.po; do
  [ -e "$po" ] || continue
  lang=$(basename "$po" .po)
  install -d "$STAGE/usr/share/locale/$lang/LC_MESSAGES"
  msgfmt -o "$STAGE/usr/share/locale/$lang/LC_MESSAGES/deduper.mo" "$po"
done
# The User Manual as a web page (the app's "Open in Browser" button opens it).
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
install -d "$STAGE/usr/share/deduper"
python3 scripts/manual-html.py data/manual.md "$STAGE/usr/share/deduper/manual.html" "$VERSION"
