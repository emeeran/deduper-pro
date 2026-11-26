#!/usr/bin/env bash
# Synthetic speed and memory benchmark: N files (about 1 in 5 duplicated) in a nested tree, then a
# cold scan and a cached re-scan of it. Usage: scripts/bench.sh [FILES] [DIR]
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd)
N=${1:-100000}
DIR=${2:-$(mktemp -d /tmp/deduper-bench-XXXX)}
BIN=${DEDUPER:-$REPO/target/release/deduper}
export HOME=$DIR/home; mkdir -p "$HOME"
if [ ! -d "$DIR/tree" ]; then
  echo "building $N files in $DIR/tree ..."
  python3 - "$DIR/tree" "$N" <<'PY'
import os, random, sys
root, n = sys.argv[1], int(sys.argv[2]); random.seed(7)
blobs = [os.urandom(random.choice([2_000, 8_000, 30_000, 120_000])) for _ in range(max(1, n // 5))]
for i in range(n):
    d = os.path.join(root, f"d{i % 97}", f"s{i % 13}"); os.makedirs(d, exist_ok=True)
    data = random.choice(blobs) if random.random() < 0.2 else os.urandom(random.choice([1_500, 6_000, 25_000, 100_000]))
    open(os.path.join(d, f"f{i}.bin"), "wb").write(data)
PY
fi
du -sh "$DIR/tree" | cut -f1 | sed 's/^/tree size: /'
for run in cold cached; do
  /usr/bin/time -f "$run: %e s, %M KB peak RSS" "$BIN" scan "$DIR/tree" -q > /dev/null 2> >(tail -1 >&2) || true
done
