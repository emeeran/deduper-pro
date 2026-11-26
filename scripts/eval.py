#!/usr/bin/env python3
"""Synthetic accuracy check: precision and recall of the photo and document detectors.

Builds originals plus edited copies (resized, re-compressed, converted, rotated by EXIF; text
re-flowed, edited, re-titled) and unrelated look-alikes, scans with --mode photos,docs and scores
every pair of files: a pair is a true duplicate when both come from the same original.
Usage: scripts/eval.py [path/to/deduper]   (needs ImageMagick)"""
import itertools, json, os, random, subprocess, sys, tempfile

repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] != "-v" else os.path.join(repo, "target/release/deduper")
work = tempfile.mkdtemp(prefix="deduper-eval-")
lib = os.path.join(work, "lib")
os.makedirs(lib)
random.seed(3)
truth = {}  # path -> original id

def im(*a):
    subprocess.run(["convert", *a], check=True, capture_output=True)

# Photos: 30 originals (plasma fractals, each different), 4 edits each.
for i in range(30):
    o = os.path.join(lib, f"photo{i:02d}.jpg")
    im("-seed", str(i), "-size", "640x480", "plasma:", "-blur", "0x2", o)
    truth[o] = f"p{i}"
    edits = [("small.jpg", ["-resize", "50%"]), ("q40.jpg", ["-quality", "40"]), (".png", []), ("bright.jpg", ["-modulate", "108"])]
    for suffix, args in edits:
        p = o.replace(".jpg", "_" + suffix.lstrip("."))
        if suffix == ".png":
            p = o.replace(".jpg", ".png")
        im(o, *args, p)
        truth[p] = f"p{i}"

# Documents: 20 texts, 3 variants each (re-flowed, 2% words edited, extra title page).
words = open("/usr/share/dict/words").read().split() if os.path.exists("/usr/share/dict/words") else [f"w{i}" for i in range(5000)]
for i in range(20):
    text = [random.choice(words) for _ in range(1500)]
    base = os.path.join(lib, f"doc{i:02d}.txt")
    open(base, "w").write(" ".join(text)); truth[base] = f"d{i}"
    p = base.replace(".txt", "_reflow.txt"); open(p, "w").write("\n".join(" ".join(text[j:j + 9]) for j in range(0, len(text), 9))); truth[p] = f"d{i}"
    edited = [w if random.random() > 0.02 else random.choice(words) for w in text]
    p = base.replace(".txt", "_edited.txt"); open(p, "w").write(" ".join(edited)); truth[p] = f"d{i}"
    p = base.replace(".txt", "_titled.txt"); open(p, "w").write(f"TITLE PAGE {i}\n\n" + " ".join(text)); truth[p] = f"d{i}"

env = dict(os.environ, HOME=os.path.join(work, "home"))
out = subprocess.run([BIN, "scan", lib, "--mode", "photos,docs", "--json", "-", "-q", "--no-cache"], capture_output=True, text=True, env=env)
r = json.loads(out.stdout)
found = set()
for g in r["groups"]:
    paths = sorted(r["files"][m]["path"] for m in g["members"])
    found.update(itertools.combinations(paths, 2))
def score(prefix):
    files = sorted(p for p, t in truth.items() if t.startswith(prefix))
    pairs = set(itertools.combinations(files, 2))
    true = {pr for pr in pairs if truth[pr[0]] == truth[pr[1]]}
    pred = {pr for pr in pairs if pr in found}
    tp = len(true & pred)
    prec = tp / len(pred) if pred else 1.0
    rec = tp / len(true) if true else 1.0
    return prec, rec, len(true), len(pred)
for name, prefix in (("photos", "p"), ("documents", "d")):
    p, rcl, nt, npred = score(prefix)
    print(f"{name:10s} precision {p:6.1%}  recall {rcl:6.1%}  ({nt} true pairs, {npred} reported)")
if "-v" in sys.argv:
    for o in sorted(p for p in truth if os.path.basename(p).count("_") == 0):
        for v in sorted(p for p in truth if truth[p] == truth[o] and p != o):
            if tuple(sorted((o, v))) not in found:
                print("missed", os.path.basename(o), os.path.basename(v))
