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
  python3 - "$run" "$BIN" "$DIR/tree" <<'PY'
import resource, subprocess, sys, time
run, binary, tree = sys.argv[1:4]
t = time.time()
p = subprocess.run([binary, "scan", tree, "-q"], capture_output=True, text=True)
dt = time.time() - t
rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss // 1024
print(f"{run}: {dt:.1f} s, {rss} MB peak RSS · {p.stdout.strip().splitlines()[-1] if p.stdout.strip() else p.stderr.strip()[-200:]}")
PY
done
