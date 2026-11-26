#!/usr/bin/env bash
# Builds a small library with every kind of duplicate Deduper should find.
set -euo pipefail
D=${1:-/tmp/deduper-fixtures}
rm -rf "$D"; mkdir -p "$D"/{Photos,Backup/Photos,Downloads,Music,Music/MP3,Videos,Docs,Books,Protected}
q() { ffmpeg -v error -nostdin -y "$@"; }
# Photos: original, exact copy, resized + recompressed, PNG conversion, a different photo.
q -f lavfi -i "testsrc2=size=1600x1200:duration=1" -frames:v 1 "$D/Photos/IMG_0001.jpg"
cp -p "$D/Photos/IMG_0001.jpg" "$D/Backup/Photos/IMG_0001.jpg"
cp -p "$D/Photos/IMG_0001.jpg" "$D/Downloads/IMG_0001 (1).jpg"
q -i "$D/Photos/IMG_0001.jpg" -vf scale=800:600 -q:v 8 "$D/Downloads/IMG_0001_small.jpg"
q -i "$D/Photos/IMG_0001.jpg" "$D/Backup/Photos/IMG_0001.png"
q -f lavfi -i "mandelbrot=size=1600x1200" -frames:v 1 "$D/Photos/IMG_0002.jpg"
q -f lavfi -i "cellauto=size=1600x1200:rule=110" -frames:v 1 "$D/Photos/IMG_0003.jpg"
# Music: FLAC original, MP3 re-encode at two bitrates, an unrelated track.
q -f lavfi -i "sine=frequency=440:duration=40,volume=0.5" -f lavfi -i "anoisesrc=d=40:c=pink:a=0.2" -filter_complex "[0][1]amix=inputs=2,aecho=0.8:0.9:500:0.3" -metadata artist="Test Band" -metadata title="Song One" "$D/Music/Song One.flac"
q -i "$D/Music/Song One.flac" -b:a 320k -metadata artist="Test Band" -metadata title="Song One" "$D/Music/MP3/Song One.mp3"
q -i "$D/Music/Song One.flac" -b:a 128k "$D/Downloads/track01.mp3"
q -f lavfi -i "anoisesrc=d=40:c=brown:a=0.4" -metadata title="Other" "$D/Music/Other Song.flac"
# Videos: original, re-encode at lower resolution, unrelated.
q -f lavfi -i "testsrc=size=1280x720:rate=25:duration=12" -c:v libx264 -pix_fmt yuv420p "$D/Videos/holiday.mp4"
q -i "$D/Videos/holiday.mp4" -vf scale=640:360 -c:v libx264 -crf 32 "$D/Downloads/holiday_small.mkv"
q -f lavfi -i "life=size=640x360:rate=25" -t 12 -c:v libx264 -pix_fmt yuv420p "$D/Videos/other.mp4"
# Documents: text, near-identical edit, unrelated, and an EPUB pair sharing an ISBN.
python3 - "$D" <<'PY'
import sys, zipfile, random, os
d = sys.argv[1]
random.seed(7)
words = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon".split()
text = " ".join(random.choice(words) + str(random.randint(0, 50)) for _ in range(3000))
open(f"{d}/Docs/report.txt", "w").write(text)
open(f"{d}/Downloads/report-final.txt", "w").write(text.replace("alpha1 ", "alpha1 edited ", 1) + " signed.")
open(f"{d}/Docs/notes.txt", "w").write(" ".join(random.choice(words) for _ in range(3000)))
def epub(path, title, isbn, body):
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("OEBPS/content.opf", f'<package><metadata><dc:title>{title}</dc:title><dc:creator>A. Writer</dc:creator><dc:identifier>urn:isbn:{isbn}</dc:identifier></metadata></package>')
        z.writestr("OEBPS/ch1.xhtml", f"<html><body><p>{body}</p></body></html>")
epub(f"{d}/Books/Great Book.epub", "Great Book", "9780306406157", text[:5000])
epub(f"{d}/Downloads/great_book_v2.epub", "Great Book (2nd ed)", "9780306406157", text[:5000] + " new preface")
PY
# Exact docs, a hardlink, a symlink, and a protected copy.
cp -p "$D/Docs/report.txt" "$D/Backup/report.txt"
ln "$D/Docs/notes.txt" "$D/Docs/notes-hardlink.txt"
ln -s "$D/Docs/report.txt" "$D/Docs/report-symlink.txt"
cp -p "$D/Photos/IMG_0002.jpg" "$D/Protected/IMG_0002.jpg"
cp -p "$D/Photos/IMG_0002.jpg" "$D/Downloads/IMG_0002.jpg"
echo "fixtures in $D"
