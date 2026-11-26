#!/usr/bin/env bash
# Extract translatable strings (wrapped in tr(...)) into po/deduper.pot and merge existing .po files.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd); cd "$REPO"
xgettext --language=C --from-code=UTF-8 --keyword=tr --keyword=n_ --add-comments=TRANSLATORS \
  --package-name=deduper --package-version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)" \
  -o po/deduper.pot crates/deduper-gtk/src/*.rs crates/deduper-gtk/src/*/*.rs 2> >(grep -v "unterminated" >&2)
for po in po/*.po; do [ -e "$po" ] && msgmerge -q --update --backup=none "$po" po/deduper.pot; done
echo "po/deduper.pot: $(grep -c '^msgid' po/deduper.pot) strings"
