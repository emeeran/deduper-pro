#!/usr/bin/env bash
# Build target/rpm/deduper-<version>-1.x86_64.rpm from the release binaries (needs rpmbuild).
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd); cd "$REPO"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
WORK=$(mktemp -d)
STAGE=$WORK/stage
"$REPO/scripts/stage.sh" "$STAGE"
install -Dm644 README.md "$STAGE/usr/share/doc/deduper/README.md"
install -Dm644 LICENSE "$STAGE/usr/share/doc/deduper/copyright"
mkdir -p target/rpm
(cd "$STAGE" && find usr -type f ! -path usr/share/doc/deduper/copyright | sed 's|^|/|') > "$WORK/files.list"
rpmbuild --quiet -bb packaging/rpm/deduper.spec \
  --define "_topdir $WORK/rpmbuild" --define "deduper_version $VERSION" --define "stage $STAGE" --define "filelist $WORK/files.list" \
  --define "_build_id_links none" --define "__strip /bin/true" >/dev/null
cp "$WORK"/rpmbuild/RPMS/*/deduper-"$VERSION"-1*.rpm target/rpm/
ls target/rpm/deduper-"$VERSION"-1*.rpm
