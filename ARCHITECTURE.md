# Architecture

Deduper is a Cargo workspace with three crates. All logic that touches files lives in
`deduper-core`; the CLI and the app are thin front ends over the same functions, so a rule
enforced in the core holds everywhere.

```
crates/deduper-core   library: scan, match, choose keepers, plan, execute, undo
crates/deduper-cli    `deduper` command line tool
crates/deduper-gtk    `deduper-gtk` desktop app (GTK 4 + libadwaita)
```

## A scan, start to finish

1. **Walk** (`scan.rs`). Parallel directory walk of the chosen roots. Symlinks are never
   followed; system folders, caches, `.git`, the dupes-found folder and user exclusions are
   skipped; online-only cloud placeholders are skipped without reading them. Each file becomes a
   `FileEntry` (path, size, device, inode, link count, times, category).
2. **Drive check** (`paths::drive_kind`). Spinning disks and network shares get two readers and
   on-disk read order (`paths::physical_offset`, FIEMAP); SSDs use every core. Scans run at low
   CPU and idle I/O priority.
3. **Exact matching** (`exact.rs`). Size buckets → collapse hardlinks (same device + inode) →
   xxHash3 of head, middle and tail → full BLAKE3 only for files that still collide.
4. **Similarity** (`similar/`), per enabled mode, each reading through the fingerprint cache
   (`cache.rs`, SQLite keyed by device, inode, size, mtime and ctime):
   - `photo.rs`: decode (built-in codecs, RAW embedded previews, libheif for HEIC/AVIF), pHash +
     dHash, BK-tree search; sharpness (variance of the Laplacian) for keeper choice.
   - `audio.rs`: Chromaprint via `fpcalc`, offset-tolerant comparison; tags and MusicBrainz ids.
   - `video.rs`: duration + ten frame hashes decoded by FFmpeg.
   - `docs.rs`: text from PDF (pdftotext), EPUB, DOCX/ODT, MOBI/AZW3 (PalmDOC), CBZ page hashes;
     MinHash + LSH over word shingles.
   - names: normalized file names, review only.
5. **Grouping** (`engine.rs`). Photo and document matches form star groups (every member matches
   the group's centre directly; `hashing::star_clusters`), music and video matches use
   union-find; exact sets inside similar groups are labelled; duplicate folders are found from
   the exact groups (`find_duplicate_folders`).
6. **Keepers** (`rules.rs`). Ordered rules pick the file to keep in each group; protected files
   always win; auto select never marks a RAW's companion JPEG or a name-only group.
7. **Plan** (`plan.rs`). `build_plan` turns a selection into operations and enforces the
   invariants: one copy per group survives, protected files are never touched, only identical
   files may be deleted, linked or cloned, moves stay on their own drive.
8. **Execute** (`exec.rs`). Every operation is journalled (`journal.db`) before the file changes,
   each file is re-checked just before it is touched, moves write a `MANIFEST.jsonl`, and
   `undo` reverses a batch (including one interrupted by a crash).

## Front ends

- `deduper-cli/src/main.rs`: argument parsing, config file, text/CSV/JSON output, dry runs.
- `deduper-gtk/src/`: `main.rs` (window, sidebar, shortcuts), `setup.rs` (folders, options,
  profiles, scanning page), `results.rs` (+ `results/grid.rs`: list and thumbnail views, preview,
  compare, confirm, run, undo, history), `tidy.rs`, `prefs.rs`, `tour.rs`, `state.rs` (shared
  state and settings), `i18n.rs` (gettext).

## Tests

- `crates/deduper-core/tests/safety.rs`: invariants, round trips, randomized plans.
- `tests/e2e/cli_e2e.py`: the real CLI against a generated library.
- `tests/e2e/gui_e2e.py`: the real app under Xvfb, driven through the accessibility tree.
