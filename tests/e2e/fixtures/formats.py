"""Builds sample files for the newer formats: MOBI (PalmDOC-compressed) + EPUB with the same text,
two CBZ comics whose pages differ only in JPEG quality, a RAW file with its JPEG companion and a
renamed backup copy, an AVIF re-save, and look-alike names. Usage: formats.py OUTDIR"""
import io, os, random, struct, subprocess, sys, zipfile

out = sys.argv[1]
os.makedirs(out, exist_ok=True)
random.seed(11)
words = "river stone lantern harbor meadow copper violet thunder willow ember quartz falcon".split()
text = " ".join(random.choice(words) + str(random.randint(0, 40)) for _ in range(2500))

def palmdoc_compress(data: bytes) -> bytes:
    # Valid type-2 stream using literal runs only (1..8 byte "copy next n" codes).
    o = bytearray()
    for i in range(0, len(data), 8):
        chunk = data[i:i + 8]
        o.append(len(chunk)); o += chunk
    return bytes(o)

def mobi(path, title, author, body):
    raw = body.encode()
    recs = [palmdoc_compress(raw[i:i + 4096]) for i in range(0, len(raw), 4096)]
    exth_recs = [(100, author.encode()), (503, title.encode())]
    exth_body = b"".join(struct.pack(">II", t, 8 + len(d)) + d for t, d in exth_recs)
    exth = b"EXTH" + struct.pack(">II", 12 + len(exth_body), len(exth_recs)) + exth_body
    hlen = 0xE8
    mobi_hdr = bytearray(hlen)
    mobi_hdr[0:4] = b"MOBI"
    struct.pack_into(">I", mobi_hdr, 4, hlen)
    struct.pack_into(">I", mobi_hdr, 12, 65001)          # utf-8 (offset 28 from record start)
    name = title.encode()
    name_off = 16 + hlen + len(exth)
    struct.pack_into(">II", mobi_hdr, 0x54 - 16, name_off, len(name))
    struct.pack_into(">I", mobi_hdr, 0x80 - 16, 0x40)    # has EXTH
    struct.pack_into(">H", mobi_hdr, 0xF2 - 16, 0)       # no trailing entries
    palm = struct.pack(">HHIHHHH", 2, 0, len(raw), len(recs), 4096, 0, 0)
    rec0 = palm + bytes(mobi_hdr) + exth + name + b"\0\0"
    records = [rec0] + recs
    n = len(records)
    header = bytearray(78)
    header[0:len(title[:31])] = title[:31].encode()
    header[60:68] = b"BOOKMOBI"
    struct.pack_into(">H", header, 76, n)
    off = 78 + n * 8 + 2
    table = b""
    for i, r in enumerate(records):
        table += struct.pack(">II", off, i)
        off += len(r)
    with open(path, "wb") as f:
        f.write(bytes(header) + table + b"\0\0" + b"".join(records))

def epub(path, title, body):
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("OEBPS/content.opf", f"<package><metadata><dc:title>{title}</dc:title><dc:creator>B. Author</dc:creator></metadata></package>")
        z.writestr("OEBPS/ch1.xhtml", f"<html><body><p>{body}</p></body></html>")

os.makedirs(f"{out}/Books", exist_ok=True)
mobi(f"{out}/Books/Harbor Lights.mobi", "Harbor Lights", "B. Author", text)
epub(f"{out}/Books/harbor_lights.epub", "Harbor Lights", text)

def run(*a):
    subprocess.run(a, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

# Comics: 6 distinct pages, saved at two JPEG qualities.
os.makedirs(f"{out}/Comics", exist_ok=True)
pages = []
for i in range(6):
    p = f"{out}/page{i}.png"
    run("convert", "-size", "600x900", f"plasma:fractal", "-seed", str(100 + i), p)
    pages.append(p)
for name, q in (("Issue 1.cbz", "92"), ("issue1_lowres.cbz", "55")):
    with zipfile.ZipFile(f"{out}/Comics/{name}", "w") as z:
        for i, p in enumerate(pages):
            j = f"{out}/tmp.jpg"
            run("convert", p, "-quality", q, j)
            z.write(j, f"{i:03d}.jpg")
for p in pages:
    os.remove(p)
os.remove(f"{out}/tmp.jpg")

# RAW + companion JPEG, a renamed RAW backup, and an AVIF re-save.
os.makedirs(f"{out}/Camera", exist_ok=True)
os.makedirs(f"{out}/Backup", exist_ok=True)
run("convert", "-size", "1200x800", "plasma:fractal", "-seed", "42", f"{out}/shot.png")
run("convert", f"{out}/shot.png", "-quality", "92", f"{out}/Camera/DSC_0042.JPG")
jpg = open(f"{out}/Camera/DSC_0042.JPG", "rb").read()
open(f"{out}/Camera/DSC_0042.NEF", "wb").write(b"II*\0" + b"\0" * 8192 + jpg + b"\0" * 4096)
open(f"{out}/Backup/old_DSC_0042.NEF", "wb").write(b"II*\0" + b"\0" * 8192 + jpg + b"\0" * 4096 + b"x")
try:
    run("ffmpeg", "-y", "-i", f"{out}/shot.png", "-c:v", "libaom-av1", "-still-picture", "1", "-crf", "35", f"{out}/Backup/shot.avif")
except Exception:
    pass
os.remove(f"{out}/shot.png")

# Look-alike names with different content.
os.makedirs(f"{out}/Names", exist_ok=True)
for n, seed in (("Quarterly Report.pdf", 1), ("Quarterly Report (1).pdf", 2), ("quarterly_report_final.pdf", 3)):
    random.seed(seed)
    open(f"{out}/Names/{n}", "wb").write(os.urandom(4000))
