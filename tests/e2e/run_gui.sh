#!/usr/bin/env bash
# Builds a fresh fixture library and runs the GUI end-to-end scenario under Xvfb.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/deduper-gui-e2e-XXXX")
"$REPO/scripts/make-fixtures.sh" "$WORK/lib" >/dev/null
mkdir -p "$WORK/home"
export DEDUPER_GTK=${DEDUPER_GTK:-$REPO/target/release/deduper-gtk}
export E2E_LIB=$WORK/lib E2E_HOME=$WORK/home E2E_SHOTS=${E2E_SHOTS:-$WORK/shots}
PY=$(command -v /usr/bin/python3.12 || command -v python3)
"$REPO/tests/e2e/xrun.sh" "$PY $REPO/tests/e2e/gui_e2e.py" 2> >(grep -v -e dbus-daemon -e SpiRegistry -e DRI3 >&2)
