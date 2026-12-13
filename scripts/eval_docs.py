#!/usr/bin/env python3
"""Document detector accuracy on your own PDFs: recall per kind of variant, and false matches.

Each source PDF gets variants (its text as .txt and as an EPUB, for PDFs of 15 pages or more three
pages from another PDF added in front or at the back, 2% and 5% of the words changed, its first half alone); the library is
scanned with --mode docs and every pair is scored. Sources that already match each other are
reduced to one first. Nothing outside a temporary folder is written.

Usage: scripts/eval_docs.py [--bin PATH] [--keep] PDF_OR_FOLDER...
Needs poppler-utils (pdftotext, pdfinfo, pdfseparate, pdfunite). Set TMPDIR to put the working
folder elsewhere."""
import argparse, html, itertools, json, os, random, shutil, subprocess, sys, tempfile, zipfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VARIANTS = ["txt", "epub", "prepend3", "append3", "edit2", "edit5", "firsthalf"]
# Variants a duplicate finder is not expected to catch: reported, not counted as misses.
INFORMATIONAL = {"edit5", "firsthalf"}


def run(*cmd):
    return subprocess.run(cmd, capture_output=True, text=True)


def pages(p):
    for line in run("pdfinfo", p).stdout.splitlines():
        if line.startswith("Pages:"):
            return int(line.split()[1])
    return 0


def text(p):
    return run("pdftotext", "-q", "-enc", "UTF-8", p, "-").stdout


def make_epub(path, title, body):
    paras = "".join(f"<p>{html.escape(par)}</p>" for par in body.split("\n\n") if par.strip())
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("META-INF/container.xml", '<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>')
        z.writestr("OEBPS/content.opf", f'<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{html.escape(title)}</dc:title></metadata><manifest><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>')
        z.writestr("OEBPS/c1.xhtml", f'<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body>{paras}</body></html>')


def sources(args):
    for a in args:
        if os.path.isdir(a):
            for root, _, names in os.walk(a):
                for n in sorted(names):
                    if n.lower().endswith(".pdf"):
                        yield os.path.join(root, n)
        elif os.path.isfile(a):
            yield a


def scan(binary, lib, home, mode="docs"):
    p = run(binary, "scan", lib, "--mode", mode, "--json", "-", "-q", "--no-cache")
    return json.loads(p.stdout)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--bin", default=os.path.join(REPO, "target/release/deduper"))
    ap.add_argument("--keep", action="store_true", help="keep the working folder")
    ap.add_argument("--max-pages", type=int, default=300, help="skip longer PDFs (default 300)")
    ap.add_argument("paths", nargs="+")
    a = ap.parse_args()
    for tool in ("pdftotext", "pdfinfo", "pdfseparate", "pdfunite"):
        if not shutil.which(tool):
            sys.exit(f"{tool} not found (install poppler-utils)")
    random.seed(5)
    work = tempfile.mkdtemp(prefix="deduper-eval-docs-")
    home, orig, lib, tmp = (os.path.join(work, d) for d in ("home", "orig", "lib", "tmp"))
    for d in (home, orig, lib, tmp):
        os.makedirs(d)
    os.environ["HOME"] = home
    try:
        # 1. Sources with real text (at least 300 words in the first three pages).
        for i, s in enumerate(sources(a.paths)):
            n = pages(s)
            if 2 <= n <= a.max_pages and len(run("pdftotext", "-q", "-l", "3", s, "-").stdout.split()) >= 300:
                shutil.copy(s, os.path.join(orig, f"d{i:04d}.pdf"))
        # Keep one source per group of sources that already match each other (exact copies too).
        r = scan(a.bin, orig, home, "docs,exact")
        dropped = {os.path.basename(r["files"][m]["path"]) for g in r["groups"] for m in sorted(g["members"])[1:]}
        srcs = sorted(os.path.join(orig, n) for n in os.listdir(orig) if n not in dropped)
        if len(srcs) < 2:
            sys.exit("need at least two PDFs with text")
        # 2. Variants.
        truth, kind = {}, {}
        for k, s in enumerate(srcs):
            stem = os.path.basename(s)[:-4]
            o = os.path.join(lib, stem + ".pdf")
            shutil.copy(s, o)
            truth[o], kind[o] = stem, "orig"
            full = text(s)
            words = full.split()
            other = os.path.join(tmp, stem + "-other")
            os.makedirs(other)
            run("pdfseparate", "-f", "1", "-l", "3", srcs[(k + 1) % len(srcs)], os.path.join(other, "x%d.pdf"))
            extra = sorted(os.path.join(other, f) for f in os.listdir(other))
            half = os.path.join(tmp, stem + "-half")
            os.makedirs(half)
            run("pdfseparate", "-f", "1", "-l", str(max(1, pages(s) // 2)), s, os.path.join(half, "h%d.pdf"))
            halves = sorted((os.path.join(half, f) for f in os.listdir(half)), key=lambda f: int(os.path.basename(f)[1:-4]))
            v = {name: os.path.join(lib, f"{stem}_{name}.{ext}") for name, ext in
                 [("txt", "txt"), ("epub", "epub"), ("prepend3", "pdf"), ("append3", "pdf"), ("edit2", "txt"), ("edit5", "txt"), ("firsthalf", "pdf")]}
            open(v["txt"], "w").write(full)
            make_epub(v["epub"], stem, full)
            # Three extra pages only leave a long document "the same" one.
            if pages(s) >= 15:
                run("pdfunite", *extra, s, v["prepend3"])
                run("pdfunite", s, *extra, v["append3"])
            for name, rate in (("edit2", 0.02), ("edit5", 0.05)):
                open(v[name], "w").write(" ".join(w if random.random() > rate else random.choice(words) for w in words))
            if len(halves) > 1:
                run("pdfunite", *halves, v["firsthalf"])
            elif halves:
                shutil.copy(halves[0], v["firsthalf"])
            for name, p in v.items():
                if os.path.exists(p):
                    truth[p], kind[p] = stem, name
        # 3. Scan and score every pair.
        r = scan(a.bin, lib, home)
        found, mixed = set(), []
        for g in r["groups"]:
            paths = sorted(r["files"][m]["path"] for m in g["members"])
            found.update(itertools.combinations(paths, 2))
            if len({truth.get(p) for p in paths}) > 1:
                mixed.append(paths)
        false = [p for p in found if truth.get(p[0]) != truth.get(p[1])]
        by_stem = {t: p for p, t in truth.items() if kind[p] == "orig"}
        print(f"{len(srcs)} source PDFs ({len(dropped)} near-copies among the inputs set aside)")
        print(f"groups: {len(r['groups'])}   mixed groups: {len(mixed)}   false pairs: {len(false)}   errors: {len(r['errors'])}")
        for name in VARIANTS:
            cand = [p for p, k in kind.items() if k == name]
            hit = sum(1 for p in cand if tuple(sorted((p, by_stem[truth[p]]))) in found)
            note = "  (not expected)" if name in INFORMATIONAL else ""
            print(f"  recall {name:10s} {hit:4d}/{len(cand)}  {100 * hit / max(len(cand), 1):5.1f}%{note}")
        for g in mixed[:5]:
            print("  mixed:", " ".join(os.path.basename(p) for p in g[:8]))
    finally:
        if a.keep:
            print("working folder:", work)
        else:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
