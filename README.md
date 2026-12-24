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
| Photos | EXIF-rotated, downscaled 64-bit pHash + dHash in all eight orientations (mirrored and rotated copies match), BK-tree search, aspect-ratio guard |
| Music | Chromaprint fingerprints (via `fpcalc`) with offset search; tag + duration fallback |
| Videos | Duration within 2% and 8 of 10 frame pHashes matching (frames decoded by FFmpeg at 32×32) |
| Documents & ebooks | Normalized text → word 3-shingles → MinHash + LSH; EPUB ISBN/title/author |
| Deep scan | All of the above |

Exact copies inside a similar group are labelled "identical copy".

## New in 0.4.0

- **Clean-ups never overwrite another file**: a move or a trashed file is refused if its new name was taken at the last moment, and the temporary files of a clean-up always get an unused name.
- **Duplicate folders are found when you scan `.` or a linked folder**: before, a relative path or a link to the folder hid them.
- **`deduper --version` and `deduper scan --help` report success** (exit code 0) to scripts.

## New in 0.3.0

- **Keeps your computer responsive while scanning**: scans run at idle priority on half the cores, back off when memory runs short, and read without flooding the disk cache. Network shares get eight readers.
- **Scans use 40% less memory**: a smaller per-file record, and each folder's path is stored once and shared by its files.
- **Photos: cropped, padded and watermarked copies are found**: a copy with its edges cut off, a border added or a logo stamped on now matches its original. Photos are re-analysed once after upgrading.
- **Videos are fingerprinted faster**: several frames are decoded per FFmpeg call, black videos and silent tracks no longer match each other.
- **More accurate matching**: false matches and missed files found in an accuracy audit are fixed.
- **A faster, steadier app**: file work runs off the window's thread, the results list keeps its rows when searching and filtering, and a clean-up no longer crashes the app. Duplicate folders linked to the same target are found, and the banner drops folders a clean-up changed.
- **The scan-done notification brings the window back.**

## New in 0.2.9

- **Much faster scans of network shares and spinning disks**: files are no longer opened just to tell their type; the extension decides, and only files that may be duplicates (or have no known extension) are read. An exact scan of 5,400 files on a NAS went from 5 minutes to under 10 seconds.
- **Small files are read once**: files up to 12 KB are fully hashed in the same read as their quick fingerprint.
- **The fingerprint cache keeps what you still use**: fingerprints reused by a scan are no longer dropped after 30 days, so a monthly scan doesn't re-read everything.
- **Stop a running clean-up**: a **Stop** button appears while files are moved, trashed, linked or deleted. Files already handled stay handled (and can be undone); the rest are left untouched.
- **Lighter Fix Duplicates**: the scan results are shared instead of copied when you fix duplicates and when you undo, saving tens of MB on large scans.
- **Smoother preview**: photos in the preview pane are decoded in the background, so scrolling through photos on a slow drive no longer freezes the window, and HEIC and RAW previews work.
- **Smaller saved reports**: empty media facts are left out of JSON reports, and reports are written straight to disk.

## New in 0.2.8

- **Photo scans use far less memory and run faster**: JPEGs and camera RAW previews are decoded at a reduced size straight away instead of full size, and other formats share a memory budget instead of all decoding at once. Scanning 48-megapixel photos on 12 cores went from 1.7 GB to under 70 MB and is about 5× faster. Photos are re-analysed once after upgrading.
- **Leaner thumbnail grid**: thumbnails use the same reduced-size decoding, and only the most recently shown ones are kept in memory.
- **Import from CSV opens where you exported**: the file dialog starts in the folder of your last export or import (or your home folder), so an edited sheet is right there.
- **Security updates**: the ZIP and SQLite libraries and other dependencies are updated to versions without the reported vulnerabilities.

## New in 0.2.7

- **Faster scans and matching**: release builds are now optimized as a whole program, so hashing and comparing files runs faster.

## New in 0.2.6

- **Fix Duplicates is 10–15× faster**: the undo history and the Trash's records are now written to disk in batches instead of once per file, so moving, trashing or deleting thousands of duplicates takes seconds instead of a minute or more. An interrupted run can still be undone.
- **Mirrored and rotated photos**: a copy that was flipped or turned by 90°, 180° or 270° (without an orientation tag to undo it) is now found.
- **Fewer wrong photo matches**: photos only join a group when they match its main photo directly, so a chain of near-matches no longer pulls unrelated pictures together, and a finer 256-bit check tells apart photos that merely share a layout. Lightly cropped or framed copies are found less often; the Loose strictness keeps more of them.
- **Documents in any format**: a long PDF and its text or EPUB version are now compared on the same first 20,000 words, so they match much more often, and documents also group only by direct matches.
- Photos and documents are re-analysed once after upgrading; music and video results stay cached.

## New in 0.2.5

- **Foldable groups**: the arrow at the start of each group header folds it to one line (showing how many of its files are selected); Left and Right fold or unfold the highlighted group, and *Collapse All Groups* in the toolbar folds or unfolds them all. Folding never changes the selection.
- **No more freeze on Fix Duplicates**: the selected files used to be checked on the window's own thread (two disk look-ups per file, so thousands of files or a slow or network drive stalled the window before the confirmation appeared). The checks now run in the background with a spinner in the bottom bar, free space is looked up once per drive, and Tidy up's Undo also runs in the background.

## New in 0.2.4

- **CSV export and import**: *Export or Import* in the results toolbar saves the results as CSV with a `keeper`, `selected` and `excluded` column for every file, alongside the checksums and media details. Edit the sheet (any spreadsheet; comma, semicolon or tab separated) and *Import from CSV…* brings it back as a review. The import keeps the same safety rules as the app: a keeper is never selected, every group keeps at least one copy, protected files stay unselected, and each file is re-checked against the disk (gone files leave their group, changed files are unselected). A hand-written sheet needs only `group`, `path` and `size` columns. `deduper scan --format csv` writes the same columns with the recommended selection, and `deduper apply results.csv --action trash --execute` acts on an edited sheet.
- **User Manual**: in the main menu below *Welcome Tour* (or F1): fifteen chapters from getting started to troubleshooting, with a chapter list, search, and an *Open in Browser* button for the HTML copy installed at `/usr/share/deduper/manual.html`.

## New in 0.2.3

- **Collapsible sidebar**: the button at the left of the header bar (or F9) hides the scan types for more room; the choice is remembered.
- **Exclude a group from selection**: right-click a group (or long-press, or press the Menu key) and choose *Exclude Group from Selection*. Its files are unselected and stay out of Auto Select, the folder tools and Fix until you include it again from the same menu.
- **Save results for later**: *Save for Later* (bookmark button in the results toolbar, or Ctrl+S) keeps the results with your selection, keepers and excluded groups. Saved reviews are listed in History (Open, or forget), and *Open Saved Results…* in the main menu (Ctrl+O) opens one from any folder, including a `deduper scan --json` report. On opening, every file is checked against the disk: files that are gone leave their group, changed files are unselected, and a group whose kept copy changed is excluded, so nothing is acted on from stale facts.
- CLI: `deduper saved` lists saved reviews, and `deduper apply REVIEW.json --action …` acts on a saved review's selection.

## New in 0.2.2: cloud drives

Google Drive, OneDrive, Dropbox, Box, pCloud, MEGA and the 40-odd other services [rclone](https://rclone.org) speaks.

- **Add Cloud Drive…** on the first step lists the drives set up in rclone, and connects new ones: choose the provider, and your browser opens its sign-in page (rclone keeps the token on this computer; Deduper never sees a password). MEGA signs in with email and password, so it is set up with `rclone config` in a terminal.
- **Nothing is downloaded.** Every file is listed with the checksum the provider already stores (MD5 or SHA-1/SHA-256 on Google Drive, QuickXorHash on OneDrive, Dropbox's content hash, SHA-1 on Box), and files with the same size and checksum are exact duplicates.
- **Clean-up stays on the drive**: duplicates move server-side into `dupes-found/<date>/` inside the scanned folder, keeping their layout, with a `MANIFEST.jsonl`. Each file and its keeper are listed again first; anything that changed is skipped. Undo from the toast or History. Emptying a batch deletes a copy only while its keeper is intact (providers with a trash keep it there for a while).
- Protected folders work as usual (`--ref gdrive:Library`). Cloud scans find exact copies only (similar photos and music need the files locally), are scanned separately from folders on this computer, and skip Google Docs/Sheets/Slides, which have no checksum.
- CLI: `deduper cloud list`, `deduper cloud connect gdrive drive`, and any `remote:folder` as a scan path: `deduper scan gdrive:Photos --ref gdrive:Library --action move --execute`.
- Needs `rclone` (a recommended dependency of the package). Ubuntu's and Debian's rclone build leaves out MEGA; install rclone from rclone.org for it.

Folders synced to the computer (Google Drive for desktop, OneDrive via `onedrive`/`abraunegg`, Dropbox, Nextcloud) and FUSE mounts (`rclone mount`, GNOME Online Accounts) can also be scanned as ordinary folders, with every detector; online-only placeholders are skipped rather than downloaded.

## New in 0.2.1

- **More formats**: HEIC/HEIF/AVIF photos (via libheif), camera RAW files (embedded preview; a RAW and the JPEG saved beside it count as one shot and are never split by auto select), MOBI/AZW3 ebooks matched against EPUB/PDF, CBZ comics compared page by page, songs with the same MusicBrainz recording id, and a **similar names** detector ("Report (1).pdf", "report_final.pdf") shown for review only.
- **Duplicate folders**: whole folders that are copies of each other are listed in a banner, with a dialog to keep one folder and select the copies in the others.
- **Tidy up**: empty folders, empty files and broken links, moved to the Trash as one undoable batch (sidebar page, or `deduper tidy`).
- **Thumbnail view** of the results (any photo format, a frame for videos), **J/K** to jump between groups, and **Export** to CSV, an HTML report or JSON.
- **Keeper rules editor** in Preferences (order rules, prefer or avoid folders), **saved profiles** of folders and options, a **welcome tour**, and a layout that works in narrow windows.
- **Pause / Resume** a scan. Spinning disks and network shares are read with two readers in on-disk order; online-only cloud files (Nextcloud, iCloud and similar placeholders) are skipped, never downloaded.
- **Copy-on-write clones** (btrfs, XFS, bcachefs) as a new action: the space is shared but each file stays independent. Undoable.
- **Permanent delete gets a 15-second Undo**: files are staged first and deleted when the toast closes; deletes left staged by a closed app finish on the next start.
- Before you confirm: free space on each affected drive, and warnings when files have other hardlinks or sit on a snapshotting file system (btrfs, ZFS).
- **Weekly check** (Preferences): a systemd user timer scans your saved folders read-only and notifies you when new duplicates exceed 50 MB.
- **File manager integration**: "Find Duplicates" on folders in Files (with `python3-nautilus`), Dolphin and Nemo, and `deduper-gtk FOLDER…` opens with those folders.
- CLI: `tidy`, `restore BATCH_FOLDER` (works from the MANIFEST even without the journal), `cache stats|clear`, `--format csv|json`, `~/.config/deduper/config.toml` defaults, shell completions, a man page and `--version`.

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
- Copy-on-write clones byte-verify like links, keep the original's permissions and date, and are refused across drives.
- A crash or power cut mid-batch is recoverable: `deduper undo <batch>` also puts back files whose move finished but was not yet journalled. A test kills the process mid-batch to check this.
- Randomized tests build random libraries, click random selections and actions, and check that every content survives and undo restores the library byte for byte.
- Every action is written to a journal (`~/.local/share/deduper/journal.db`) before files change. Moves, Trash and link replacements can be undone from History or `deduper undo`. Interrupted batches are flagged on next launch.
- Moved files keep their full original path under `dupes-found/<timestamp>/`, with a `MANIFEST.jsonl` so they can be restored by hand.
- One `dupes-found` per drive: files on another drive go to `<that drive's mount point>/dupes-found/`, so every move is a single atomic rename and never a copy. If that drive is read-only, they fall back to `~/dupes-found` with a verified copy, and the dry run says so.
- Moved duplicates are not kept forever. After 30 days the app offers to empty them at startup (Remind Me Later snoozes for a week) and `deduper history` prints a hint. Emptying deletes a moved copy only while its keeper still exists and, for exact matches, is still byte-identical; otherwise the copy stays and can still be undone. Set `DEDUPER_STALE_DAYS` to change the 30 days.
- System folders (`/usr`, `/etc`, `/var`, …) are refused.

## Footprint

Measured in this repo's sandbox (4 cores; its virtual disk reports as a spinning disk, so scans use two readers in on-disk order):

| | |
| --- | --- |
| CLI binary | 7.7 MB (static Rust, stripped) |
| GUI binary | 8.0 MB (uses system GTK 4 / libadwaita) |
| 100,000 files / 3.5 GB, exact mode, first scan | 3.1 s, 75 MB peak RSS |
| Same tree re-scanned with the fingerprint cache | 1.2 to 1.6 s |

Run `scripts/bench.sh [FILES]` to measure on your machine, and `scripts/eval.py` for detector accuracy (on its synthetic set: photos 100% precision / 98.7% recall, documents 100% / 100%).

No daemon, no network access, no telemetry. Fingerprints are cached in `~/.cache/deduper/fingerprints.db` keyed by inode, size, mtime and ctime, so changed files are always re-read.

## Install

### Debian/Ubuntu (.deb)

```sh
sudo apt install ./deduper_0.4.0_amd64.deb
```

Use `apt install`, not `dpkg -i`: apt also installs everything Deduper needs, including `libchromaprint-tools` (music matching), `ffmpeg` (video matching and previews), `poppler-utils` (PDF text), `libheif-examples` (HEIC/AVIF) and `libnotify-bin` (weekly-check notifications). The package also installs the weekly-check timer (off until you turn it on), file manager actions, shell completions and `man deduper`. The package targets Ubuntu 24.04+ and Debian 13+ (GTK 4.14, libadwaita 1.5). Build it yourself with `make deb`, which writes `target/deb/deduper_<version>_amd64.deb`; set `DEB_MAINTAINER="Name <email>"` for a published build.

### Fedora/openSUSE (.rpm)

`make rpm` builds `target/rpm/deduper-<version>-1.x86_64.rpm` from the release binaries.

### Flatpak

`packaging/flatpak/dev.deduper.Deduper.yml` builds against the GNOME 47 runtime with vendored crates (`scripts/flatpak-cargo-sources.py`). `make flatpak` builds and installs it for your user.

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

- `tests/e2e/cli_e2e.py` (32 tests): builds a media library with `scripts/make-fixtures.sh` (exact copies, resized and converted photos, MP3 re-encodes of a FLAC, a re-encoded video, edited text, two EPUB editions, a hardlink, a symlink, a protected folder), then runs the real binary for every scan mode and action and checks the disk: dry runs change nothing, move/trash/hardlink undo restores the library byte for byte, files edited after the scan are skipped, a missing keeper keeps its copy, similar files cannot be deleted, cache and cold scans agree, a library on a second drive gets its own dupes-found (needs root to mount a tmpfs, or `DEDUPER_E2E_VOL`),, `empty-old` deletes only copies whose keeper is intact, and the 0.2.1 features: new formats (MOBI, CBZ, RAW+JPEG, AVIF, similar names), duplicate folders, tidy and undo, restore from a manifest without the journal, CSV, the config file, the cache commands, completions, a simulated crash mid-batch, clones on file systems without support, and a cloud drive (a local-type rclone remote standing in for Google Drive): same groups as a local scan, only on-drive moves allowed, protected folders untouched, undo restores the drive; a review saved in the app is applied with its selection and excluded group, and an exported CSV edited in a spreadsheet is applied as edited.
- `tests/e2e/gui_e2e.py` (90 checks): starts the desktop app under Xvfb and drives it through the accessibility tree like a user: picks Deep scan, scans, checks the headline numbers, tries to tick every copy in a group (refused), selects similar groups, previews, fixes, confirms, undoes from the toast, checks History, confirms a permanent delete of similar files is refused, then restarts to check the 30-day empty prompt (snooze, then empty), Tidy up, Preferences, duplicate folders, the welcome tour, a cloud drive end to end (Add Cloud Drive, scan, on-drive move, undo, History), hiding the sidebar (remembered), excluding a group from its menu, saving the review then reopening it from History, the User Manual (menu position, F1, search), exporting to CSV then importing an edited copy, and folding groups. Screenshots of each step land in `$E2E_SHOTS`.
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
deduper scan ~/Photos --format csv > dupes.csv
deduper tidy ~/Downloads --execute      # empty folders, empty files, broken links -> Trash
deduper restore ~/dupes-found/2026-11-26_101500 --execute
deduper completions bash > ~/.local/share/bash-completion/completions/deduper
```

Defaults for any option can go in `~/.config/deduper/config.toml`:

```toml
mode = "exact,photos"
exclude = ["Steam", "*.tmp"]
ref = ["~/Pictures/Library"]
```

The CLI is a dry run unless you pass `--execute`. Exit codes: 0 no duplicates, 1 duplicates found, 2 error, 3 partial.

## Layout

```
crates/deduper-core   scan, exact pipeline, similarity analyzers, rules, plan, journalled executor
crates/deduper-cli    `deduper` command
crates/deduper-gtk    `deduper-gtk` desktop app (GTK 4 + libadwaita)
data/                 desktop file, metainfo, icons, systemd timer, file manager actions, man page
packaging/            Flatpak manifest, RPM spec
po/                   translation template
scripts/              packaging, fixtures, benchmark and evaluation helpers
```

See [ARCHITECTURE.md](ARCHITECTURE.md) for how a scan flows through the code and [CONTRIBUTING.md](CONTRIBUTING.md) to help. [docs/DOCUMENTATION.md](docs/DOCUMENTATION.md) is the full technical reference, and [docs/USER_MANUAL.md](docs/USER_MANUAL.md) is the simple printable user guide.

## Privacy

Deduper works entirely offline. It never sends your files, their names, fingerprints or anything else anywhere, has no telemetry and no update checks. Everything it stores (settings, the fingerprint cache, the action journal) stays in your home folder. The one exception is a cloud drive you add yourself: then rclone lists that drive's files (names, sizes, checksums) from your provider, and moves duplicates within it when you confirm.

## Not yet done

- Matching a short clip inside a longer video, and looking inside archives (zip, tar).
- `io_uring` reads and a live watch mode.
- Translations: the setup is in place (`po/`), but no languages yet and only part of the interface is wrapped.
- AppImage, and publishing to Flathub.

## Licence

MIT OR Apache-2.0, at your choice, for the whole project (the GTK app included). All dependencies are compatible with this: GTK and libadwaita are LGPL and linked dynamically, and the optional tools (`fpcalc`, `ffmpeg`, `pdftotext`) run as separate programs, so their licences don't extend to Deduper.
