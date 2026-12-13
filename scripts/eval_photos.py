#!/usr/bin/env python3
"""Photo detector accuracy on your own photos: recall per kind of edit, and false matches.

Each source photo is copied and edited 14 ways (resized, re-compressed, converted, recoloured,
cropped, framed, watermarked, rotated, mirrored); the library is scanned with --mode photos and
every pair is scored: a pair should match exactly when both come from the same source photo.
Sources that already match each other (bursts, copies) are reduced to one first, so they do not
count as false matches. Nothing outside a temporary folder is written.

Usage: scripts/eval_photos.py [--bin PATH] [--keep] PHOTO_OR_FOLDER...
Needs Python Pillow. Set TMPDIR to put the working folder elsewhere."""
import argparse, itertools, json, os, shutil, subprocess, sys, tempfile

from PIL import Image, ImageDraw, ImageEnhance, ImageOps

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def watermark(im):
    ImageDraw.Draw(im).rectangle((im.width * 0.6, im.height * 0.88, im.width * 0.98, im.height * 0.97), fill="white")
    return im


# name -> (edit, file extension, save options)
EDITS = {
    "resize50": (lambda im: im.resize((im.width // 2, im.height // 2)), "jpg", {"quality": 90}),
    "q40": (lambda im: im, "jpg", {"quality": 40}),
    "png": (lambda im: im, "png", {}),
    "webp": (lambda im: im, "webp", {"quality": 90}),
    "gray": (lambda im: ImageOps.grayscale(im).convert("RGB"), "jpg", {"quality": 90}),
    "bright108": (lambda im: ImageEnhance.Brightness(im).enhance(1.08), "jpg", {"quality": 90}),
    "contrast120": (lambda im: ImageEnhance.Contrast(im).enhance(1.2), "jpg", {"quality": 90}),
    "watermark": (watermark, "jpg", {"quality": 90}),
    "crop5": (lambda im: im.crop((im.width * 5 // 100, im.height * 5 // 100, im.width * 95 // 100, im.height * 95 // 100)), "jpg", {"quality": 90}),
    "pad4": (lambda im: ImageOps.expand(im, border=max(4, im.width * 4 // 100), fill="white"), "jpg", {"quality": 90}),
    "rot2deg": (lambda im: im.rotate(2, resample=Image.BICUBIC), "jpg", {"quality": 90}),
    "mirror": (ImageOps.mirror, "jpg", {"quality": 90}),
    "rot90": (lambda im: im.rotate(90, expand=True), "jpg", {"quality": 90}),
    "rot180": (lambda im: im.rotate(180), "jpg", {"quality": 90}),
}
PHOTO_EXT = (".jpg", ".jpeg", ".png", ".webp", ".tif", ".tiff", ".bmp")


def sources(args):
    for a in args:
        if os.path.isdir(a):
            for root, _, names in os.walk(a):
                for n in sorted(names):
                    if n.lower().endswith(PHOTO_EXT):
                        yield os.path.join(root, n)
        elif os.path.isfile(a):
            yield a


def scan(binary, lib, home, mode="photos"):
    p = subprocess.run([binary, "scan", lib, "--mode", mode, "--json", "-", "-q", "--no-cache"], capture_output=True, text=True, env=dict(os.environ, HOME=home))
    return json.loads(p.stdout)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--bin", default=os.path.join(REPO, "target/release/deduper"))
    ap.add_argument("--keep", action="store_true", help="keep the working folder")
    ap.add_argument("paths", nargs="+")
    a = ap.parse_args()
    work = tempfile.mkdtemp(prefix="deduper-eval-photos-")
    home, orig, lib = (os.path.join(work, d) for d in ("home", "orig", "lib"))
    for d in (home, orig, lib):
        os.makedirs(d)
    try:
        # 1. Normalized originals (orientation applied, at most 2000 px).
        for i, s in enumerate(sources(a.paths)):
            try:
                im = ImageOps.exif_transpose(Image.open(s)).convert("RGB")
            except Exception:
                continue
            if min(im.size) < 200:
                continue
            im.thumbnail((2000, 2000))
            im.save(os.path.join(orig, f"o{i:04d}.jpg"), quality=92)
        # 2. Keep one source per group of sources that already match each other (exact copies too).
        r = scan(a.bin, orig, home, "photos,exact")
        dropped = {os.path.basename(r["files"][m]["path"]) for g in r["groups"] for m in sorted(g["members"])[1:]}
        truth, kind = {}, {}
        for name in sorted(os.listdir(orig)):
            if name in dropped:
                continue
            stem = name[:-4]
            im = Image.open(os.path.join(orig, name))
            p = os.path.join(lib, name)
            shutil.copy(os.path.join(orig, name), p)
            truth[p], kind[p] = stem, "orig"
            for e, (f, ext, opts) in EDITS.items():
                p = os.path.join(lib, f"{stem}_{e}.{ext}")
                f(im.copy()).save(p, **opts)
                truth[p], kind[p] = stem, e
        n = sum(1 for k in kind.values() if k == "orig")
        if n < 2:
            sys.exit("need at least two usable photos (200 px or more)")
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
        print(f"{n} source photos ({len(dropped)} near-copies among the inputs set aside) x {len(EDITS)} edits")
        print(f"groups: {len(r['groups'])}   mixed groups: {len(mixed)}   false pairs: {len(false)}   errors: {len(r['errors'])}")
        for e, (_, ext, _) in EDITS.items():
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
