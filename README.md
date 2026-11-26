<picture>
  <source media="(prefers-color-scheme: dark)" srcset="data/logo-dark.svg">
  <img alt="Deduper" src="data/logo.svg" width="360">
</picture>

# Deduper

A small, careful duplicate finder for Linux. It finds exact copies of any file plus look-alike photos, songs, videos, documents and ebooks, then moves the extras to a `dupes-found` folder, the Trash, or deletes them. Every move can be undone.

Built from the [Deduper PRD](https://claude.ai/artifact/2aFfZVsJArpMehZLobTdKa).

![Results](docs/screenshots/results.png)

## What it does

| Scan type | How duplicates are found |
| --- | --- |
| Identical files | Size buckets → inode collapse → xxHash3 of head/middle/tail → full BLAKE3 hash. Files with a unique size are never opened. |
| Photos | EXIF-rotated, downscaled 64-bit pHash + dHash, BK-tree search, aspect-ratio guard |
| Music | Chromaprint fingerprints (via `fpcalc`) with offset search; tag + duration fallback |
| Videos | Duration within 2% and 8 of 10 frame pHashes matching (frames decoded by FFmpeg at 32×32) |
| Documents & ebooks | Normalized text → word 5-shingles → MinHash + LSH; EPUB ISBN/title/author |
| Deep scan | All of the above |

Exact copies inside a similar group are labelled "identical copy".

## New in 0.2

- New logo and app icon (sidebar, window, launcher, About).
- Remembers folders, protected flags, scan type, sizes, strictness and action between launches (`~/.config/deduper/settings.json`).
- **Skip folders and patterns**: add folders or globs like `*.tmp` or `Steam` to leave out, on top of the built-in skips. Plus an "Ignore files larger than" limit.
- **Compare Side by Side** (Ctrl+E): every file in a group next to each other with picture, status, size, date and dimensions; the best size and resolution are highlighted, and any card can be made the keeper.
- Keyboard shortcuts (Ctrl+? lists them): Ctrl+N new scan, Ctrl+Enter start, Ctrl+F filter, Ctrl+A auto select, Ctrl+Shift+A select none, Delete fix, Ctrl+H history.
- A desktop notification when a scan finishes in the background, and scans run at low CPU and idle disk priority so the desktop stays responsive.

## Safety

These rules are enforced in the core library, not just the UI, and covered by `crates/deduper-core/tests/safety.rs`:

- Every group keeps at least one file. A plan that removes all copies is refused.
- Files in **Protected** folders are never moved or deleted.
- Each file is re-checked (size, mtime, inode) just before it is touched. Anything that changed since the scan is skipped.
- Symlinks are never followed. Hardlinks to the same data are reported, not "deduplicated".
- Similar (not byte-identical) files can only be moved or trashed, never permanently deleted or replaced by links.
- Permanent delete and link replacement byte-verify against the keeper first. Deleting over 100 files or 10 GB needs you to type DELETE.
- Every action is written to a journal (`~/.local/share/deduper/journal.db`) before files change. Moves, Trash and link replacements can be undone from History or `deduper undo`. Interrupted batches are flagged on next launch.
- Moved files keep their full original path under `dupes-found/<timestamp>/`, with a `MANIFEST.jsonl` so they can be restored by hand.
- One `dupes-found` per drive: files on another drive go to `<that drive's mount point>/dupes-found/`, so every move is a single atomic rename and never a copy. If that drive is read-only, they fall back to `~/dupes-found` with a verified copy, and the dry run says so.
- Moved duplicates are not kept forever. After 30 days the app offers to empty them at startup (Remind Me Later snoozes for a week) and `deduper history` prints a hint. Emptying deletes a moved copy only while its keeper still exists and, for exact matches, is still byte-identical; otherwise the copy stays and can still be undone. Set `DEDUPER_STALE_DAYS` to change the 30 days.
- System folders (`/usr`, `/etc`, `/var`, …) are refused.

## Footprint

Measured in this repo's CI-like sandbox (4 cores):

| | |
| --- | --- |
| CLI binary | 6.6 MB (static Rust, stripped) |
| GUI binary | 6.7 MB (uses system GTK 4 / libadwaita) |
| 100,000 files / 2.9 GB, exact mode | 2.4 s, 52 MB peak RSS |
| Same tree re-scanned with the fingerprint cache | 0.5 s |

No daemon, no network access, no telemetry. Fingerprints are cached in `~/.cache/deduper/fingerprints.db` keyed by inode, size, mtime and ctime, so changed files are always re-read.

## Install (Debian/Ubuntu .deb)

```sh
sudo apt install ./deduper_0.2.0_amd64.deb
```

Use `apt install`, not `dpkg -i`: apt also installs everything Deduper needs, including `libchromaprint-tools` (music matching), `ffmpeg` (video matching and previews) and `poppler-utils` (PDF text). The package targets Ubuntu 24.04+ and Debian 13+ (GTK 4.14, libadwaita 1.5). Build it yourself with `make deb`, which writes `target/deb/deduper_<version>_amd64.deb`; set `DEB_MAINTAINER="Name <email>"` for a published build.

## Build and run

Requirements: Rust 1.80+, GTK 4.14+, libadwaita 1.5+. Optional at runtime: `fpcalc` (Chromaprint) for acoustic music matching, `ffmpeg`/`ffprobe` for video matching, `pdftotext` (poppler) for PDF text, no GStreamer needed (video previews use an FFmpeg still).

```sh
# Debian/Ubuntu 24.04+
sudo apt install build-essential libgtk-4-dev libadwaita-1-dev libchromaprint-tools ffmpeg poppler-utils
# Fedora
sudo dnf install gtk4-devel libadwaita-devel chromaprint-tools ffmpeg-free poppler-utils

make            # cargo build --release
make test
make install    # into ~/.local (PREFIX=/usr/local to change)
deduper-gtk
```

## Tests

```sh
make test   # unit + integration tests of the core (safety invariants)
make e2e    # everything: core tests, CLI end-to-end, desktop app end-to-end
```

- `tests/e2e/cli_e2e.py` (19 tests): builds a media library with `scripts/make-fixtures.sh` (exact copies, resized and converted photos, MP3 re-encodes of a FLAC, a re-encoded video, edited text, two EPUB editions, a hardlink, a symlink, a protected folder), then runs the real binary for every scan mode and action and checks the disk: dry runs change nothing, move/trash/hardlink undo restores the library byte for byte, files edited after the scan are skipped, a missing keeper keeps its copy, similar files cannot be deleted, cache and cold scans agree, a library on a second drive gets its own dupes-found (needs root to mount a tmpfs, or `DEDUPER_E2E_VOL`), and `empty-old` deletes only copies whose keeper is intact.
- `tests/e2e/gui_e2e.py` (36 checks): starts the desktop app under Xvfb and drives it through the accessibility tree like a user: picks Deep scan, scans, checks the headline numbers, tries to tick every copy in a group (refused), selects similar groups, previews, fixes, confirms, undoes from the toast, checks History, confirms a permanent delete of similar files is refused, then restarts to check the 30-day empty prompt (snooze, then empty). Screenshots of each step land in `$E2E_SHOTS`.
  Needs `xvfb xdotool imagemagick at-spi2-core python3-pyatspi`.

## CLI

```sh
deduper scan ~/Pictures ~/Downloads --ref ~/Pictures/Library --mode exact,photos
deduper scan ~/Music --mode music --action move --similar            # dry run
deduper scan ~/Music --mode music --action move --similar --execute  # do it
deduper undo            # undo the last batch
deduper history
deduper empty-old                   # list moved duplicates older than 30 days (dry run)
deduper empty-old --days 60 --execute
deduper scan ~/Docs --json report.json && deduper apply report.json --action trash --execute
```

The CLI is a dry run unless you pass `--execute`. Exit codes: 0 no duplicates, 1 duplicates found, 2 error, 3 partial.

## Layout

```
crates/deduper-core   scan, exact pipeline, similarity analyzers, rules, plan, journalled executor
crates/deduper-cli    `deduper` command
crates/deduper-gtk    `deduper-gtk` desktop app (GTK 4 + libadwaita)
scripts/              fixture generator and screenshot helpers
```

## Not yet done (from the PRD)

- HEIC/AVIF and RAW photo decoding (they are found by exact match only).
- MOBI/AZW3 text extraction (exact match only).
- `io_uring` reads, physical-offset ordering on HDDs, reflink replacement.
- Flatpak packaging.
- Saved scan profiles.

## Licence

MIT OR Apache-2.0, at your choice, for the whole project (the GTK app included). All dependencies are compatible with this: GTK and libadwaita are LGPL and linked dynamically, and the optional tools (`fpcalc`, `ffmpeg`, `pdftotext`) run as separate programs, so their licences don't extend to Deduper.
