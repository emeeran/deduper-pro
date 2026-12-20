#!/usr/bin/env python3
"""Video detector accuracy on your own videos: recall per kind of edit, and false matches.

Each source video is cut to its first minute and made the original (H.264, at most 1280 px wide,
no sound), then copied and edited 14 ways (re-compressed, resized, other codecs and containers,
fewer frames per second, sparse keyframes, cropped, letterboxed, a logo, recoloured, mirrored,
the start cut); the library is scanned with --mode videos and every pair is scored: a pair should
match exactly when both come from the same source. Sources that already match each other are
reduced to one first, so they do not count as false matches. Nothing outside a temporary folder
is written.

Usage: scripts/eval_videos.py [--bin PATH] [--keep] VIDEO_OR_FOLDER...
Needs FFmpeg with libx264, libx265 and libvpx-vp9. Making the copies is slow (about 15 minutes
for 30 videos on 8 cores). Set TMPDIR to put the working folder elsewhere."""
import argparse, itertools, json, os, shutil, subprocess, sys, tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
X264 = ["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p"]

# name -> (output options, file extension). Every edit keeps the original's length, except
# cut1pct, which drops the first 1% (within the detector's 2% length tolerance).
EDITS = {
    "crf35": (X264 + ["-crf", "35"], "mp4"),
    "half": (["-vf", "scale=trunc(iw/4)*2:-2"] + X264 + ["-crf", "26"], "mp4"),
    "hevc": (["-c:v", "libx265", "-preset", "ultrafast", "-crf", "30", "-pix_fmt", "yuv420p", "-x265-params", "log-level=error"], "mkv"),
    "vp9": (["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", "40", "-deadline", "realtime", "-cpu-used", "8"], "webm"),
    "remux": (["-c", "copy"], "mkv"),
    "fps15": (["-r", "15"] + X264 + ["-crf", "23"], "mp4"),
    "sparsekeys": (X264 + ["-crf", "23", "-g", "600", "-keyint_min", "600", "-sc_threshold", "0"], "mp4"),
    "crop5": (["-vf", "crop=trunc(iw*0.45)*2:trunc(ih*0.45)*2"] + X264 + ["-crf", "23"], "mp4"),
    "letterbox": (["-vf", "pad=iw:trunc(ih*4/6)*2:0:(oh-ih)/2:black"] + X264 + ["-crf", "23"], "mp4"),
    "logo": (["-vf", "drawbox=x=iw*0.6:y=ih*0.88:w=iw*0.38:h=ih*0.09:color=white:t=fill"] + X264 + ["-crf", "23"], "mp4"),
    "bright": (["-vf", "eq=brightness=0.06"] + X264 + ["-crf", "23"], "mp4"),
    "gray": (["-vf", "hue=s=0"] + X264 + ["-crf", "23"], "mp4"),
    "mirror": (["-vf", "hflip"] + X264 + ["-crf", "23"], "mp4"),
    "cut1pct": (None, "mp4"),
}
VIDEO_EXT = (".mp4", ".mkv", ".webm", ".mov", ".avi", ".m4v", ".wmv", ".flv", ".mpg", ".mpeg", ".ts", ".3gp")


def sources(args):
    for a in args:
        if os.path.isdir(a):
            for root, _, names in os.walk(a):
                for n in sorted(names):
                    if n.lower().endswith(VIDEO_EXT):
                        yield os.path.join(root, n)
        elif os.path.isfile(a):
            yield a


def ffmpeg(*args):
    return subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-y", *args], capture_output=True).returncode == 0


def duration(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path], capture_output=True, text=True).stdout
    try:
        return float(out)
    except ValueError:
        return 0.0


def scan(binary, lib, home, mode="videos"):
    p = subprocess.run([binary, "scan", lib, "--mode", mode, "--json", "-", "-q", "--no-cache"], capture_output=True, text=True, env=dict(os.environ, HOME=home))
    return json.loads(p.stdout)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--bin", default=os.path.join(REPO, "target/release/deduper"))
    ap.add_argument("--keep", action="store_true", help="keep the working folder")
    ap.add_argument("paths", nargs="+")
    a = ap.parse_args()
    work = tempfile.mkdtemp(prefix="deduper-eval-videos-")
    home, orig, lib = (os.path.join(work, d) for d in ("home", "orig", "lib"))
    for d in (home, orig, lib):
        os.makedirs(d)
    try:
        # 1. Originals: the first minute, at most 1280 px wide, no sound.
        for i, s in enumerate(sources(a.paths)):
            if duration(s) < 4:
                continue
            o = os.path.join(orig, f"v{i:03d}.mp4")
            if not ffmpeg("-i", s, "-t", "60", "-an", "-sn", "-dn", "-vf", "scale='min(1280,iw)':-2", *X264, "-crf", "18", o):
                print("skipped (could not convert):", s, file=sys.stderr)
        # 2. Keep one source per group of sources that already match each other.
        r = scan(a.bin, orig, home)
        dropped = {os.path.basename(r["files"][m]["path"]) for g in r["groups"] for m in sorted(g["members"])[1:]}
        truth, kind = {}, {}
        for name in sorted(os.listdir(orig)):
            if name in dropped:
                continue
            stem, src = name[:-4], os.path.join(orig, name)
            p = os.path.join(lib, name)
            shutil.copy(src, p)
            truth[p], kind[p] = stem, "orig"
            for e, (opts, ext) in EDITS.items():
                p = os.path.join(lib, f"{stem}_{e}.{ext}")
                if e == "cut1pct":
                    ok = ffmpeg("-ss", f"{duration(src) * 0.01:.3f}", "-i", src, *X264, "-crf", "23", p)
                else:
                    ok = ffmpeg("-i", src, *opts, p)
                if ok:
                    truth[p], kind[p] = stem, e
                else:
                    print(f"edit {e} failed for {name}", file=sys.stderr)
        n = sum(1 for k in kind.values() if k == "orig")
        if n < 2:
            sys.exit("need at least two usable videos (4 s or longer)")
        # 3. Scan and score every pair.
        r = scan(a.bin, lib, home)
        found = set()
        mixed = []
        for g in r["groups"]:
            paths = sorted(r["files"][m]["path"] for m in g["members"])
            found.update(itertools.combinations(paths, 2))
            if len({truth.get(p) for p in paths}) > 1:
                mixed.append(paths)
        false = [p for p in found if truth.get(p[0]) != truth.get(p[1])]
        print(f"{n} source videos ({len(dropped)} near-copies among the inputs set aside) x {len(EDITS)} edits")
        print(f"groups: {len(r['groups'])}   mixed groups: {len(mixed)}   false pairs: {len(false)}   errors: {len(r['errors'])}")
        for e, (_, ext) in EDITS.items():
            hit = sum(1 for p, k in kind.items() if k == "orig" and tuple(sorted((p, p[:-4] + f"_{e}.{ext}"))) in found)
            print(f"  recall {e:12s} {hit:4d}/{n}  {100 * hit / n:5.1f}%")
        for g in mixed[:5]:
            print("  mixed:", " ".join(os.path.basename(p) for p in g[:8]), "..." if len(g) > 8 else "")
    finally:
        if a.keep:
            print("working folder:", work)
        else:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
