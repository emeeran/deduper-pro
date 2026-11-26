#!/usr/bin/env bash
# Full test run: unit + integration tests, CLI end-to-end, desktop app end-to-end.
set -euo pipefail
cd "$(dirname "$0")/../.."
echo "== unit and integration tests"; cargo test -q -p deduper-core 2>&1 | grep -E "test result|FAILED|panicked"
echo "== release build"; cargo build -q --release
echo "== CLI end-to-end"; python3 tests/e2e/cli_e2e.py
echo "== desktop app end-to-end"; ./tests/e2e/run_gui.sh
