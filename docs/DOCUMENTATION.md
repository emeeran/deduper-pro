# Deduper Pro — Technical Documentation

**Version:** 0.4.0  
**Last updated:** 2026-12-24  
**Applies to:** the `deduper` CLI, the `deduper-gtk` desktop app, and the `deduper-core` library.

This document describes how Deduper is built and how it behaves. It is the reference for
maintainers, packagers, integrators and anyone extending the project. For an end-user guide, see
[`USER_MANUAL.md`](USER_MANUAL.md); the in-app manual lives in [`../data/manual.md`](../data/manual.md).

---

## 1. What Deduper is

Deduper is an offline duplicate finder for Linux. It finds:

- byte-for-byte identical files of any type;
- visually similar photos, including resized, re-compressed, converted, mirrored, rotated and
  RAW-preview copies;
- the same recording in another format or bitrate;
- re-encoded or resized videos;
- the same text in another document or ebook format/edition;
- look-alike file names (a review aid only);
- whole folders that are copies of each other;
- exact duplicates on cloud drives that rclone can list.

It then proposes, validates and executes a clean-up: move to `dupes-found`, move to the Trash,
permanent delete, hardlink replacement, symlink replacement, or copy-on-write clone replacement.
Every local action except permanent delete can be undone. Permanent delete in the desktop app is
staged for 15 seconds so it can be cancelled.

The design rule is simple: **all file-changing logic lives in `deduper-core`**, behind
`plan::build_plan` and `exec::execute`. The CLI and GTK app are front ends over the same functions,
so an invariant enforced in the core holds everywhere.

---

## 2. Feature summary

| Capability | Detector | Notes |
| --- | --- | --- |
| Identical files | `exact.rs` | Size buckets → inode collapse → xxHash3 partial → BLAKE3 full. Unique sizes are never hashed. |
| Similar photos | `similar/photo.rs` | EXIF-rotated pHash + dHash in all eight orientations, BK-tree search, aspect-ratio guard, sharpness tie-break. |
| Similar music | `similar/audio.rs` | Chromaprint via `fpcalc`, offset-tolerant comparison; tag/MusicBrainz fallback. |
| Similar videos | `similar/video.rs` | Duration within 2% plus 8 of 10 frame pHashes; needs FFmpeg. |
| Similar documents/ebooks | `similar/docs.rs` | Text extraction → word 3-shingles → 128-permutation MinHash + LSH; ISBN and CBZ page matching. |
| Similar names | `engine.rs` | Normalized names, review only, never auto-selected. |
| Duplicate folders | `engine.rs` | Order-free signature of exact-group identities, nesting collapsed. |
| Cloud exact matching | `cloud.rs` | Provider checksums via `rclone`, nothing downloaded. |
| Tidy up | `tidy.rs` | Empty folders, zero-byte files, broken symlinks → Trash, undoable. |
| Saved reviews | `saved.rs` | Scan + selection + keepers + exclusions, re-checked on open. |
| CSV/JSON/HTML reports | `report.rs` | CSV round-trips through a spreadsheet; HTML is self-contained. |

---

## 3. Repository layout

```text
.
├── Cargo.toml                  workspace: deduper-core, deduper-cli, deduper-gtk
├── Cargo.lock
├── Makefile                    build/test/install/package targets
├── ARCHITECTURE.md             short architecture overview
├── README.md                   user-facing project overview
├── CONTRIBUTING.md             contribution rules
├── crates/
│   ├── deduper-core/           library: all scanning and file-changing logic
│   ├── deduper-cli/            `deduper` command (src/main.rs)
│   └── deduper-gtk/            `deduper-gtk` desktop app (GTK 4 + libadwaita)
├── data/
│   ├── manual.md               in-app User Manual source
│   ├── dev.deduper.Deduper.desktop
│   ├── dev.deduper.Deduper.metainfo.xml
│   ├── icons/                  scalable, symbolic and PNG icon sizes
│   ├── man/deduper.1           man page
│   ├── systemd/                weekly-check service and timer
│   └── filemanager/            Nautilus/Dolphin/Nemo actions
├── docs/                       screenshots and this documentation
├── packaging/                  Flatpak manifest and RPM spec
├── po/                         gettext translation template
├── scripts/                    packaging, fixtures, benchmark, evaluation
└── tests/e2e/                  CLI and GUI end-to-end suites
```

### Crate roles

| Crate | Binary/lib | Responsibility |
| --- | --- | --- |
| `deduper-core` | library | Walk, exact and similar detection, cache, keeper rules, plan validation, journalled execution, undo, saved reviews, reports, cloud, tidy. |
| `deduper-cli` | `deduper` | Argument parsing, config file, text/CSV/JSON output, dry runs by default. |
| `deduper-gtk` | `deduper-gtk` | Window, sidebar, setup/scanning pages, results, preview, history, preferences, tour, manual, i18n. |

The CLI and GUI never call `std::fs::remove_file` or `std::fs::rename` to implement a clean-up;
they build a `Plan` and pass it to `exec::execute`. The only GUI-side file operations are for
exports, saved reviews and staging planning, all of which use the same core helpers.

---

## 4. Architecture and data flow

```text
                    ┌────────────────────────────┐
                    │        deduper-core         │
                    │                             │
  roots/options ───▶│ scan::Walker                │
                    │   └─ FileEntry[]            │
                    │ exact::find_exact           │
                    │   └─ exact groups           │
                    │ similar::{photo,audio,...}  │
                    │   └─ similar clusters       │
                    │ engine::scan                │
                    │   └─ ScanResult             │
                    │ rules::auto_select          │
                    │   └─ Selection              │
                    │ plan::build_plan            │
                    │   └─ Plan (validated)       │
                    │ exec::execute / undo        │
                    │   └─ journal.db + files     │
                    └───────────┬─────────────────┘
                                │
                ┌───────────────┴───────────────┐
                ▼                               ▼
        deduper-cli                      deduper-gtk
   text/CSV/JSON + dry runs       setup → scanning → results → history
```

### A scan, start to finish

1. **Walk** (`scan.rs`). Parallel directory walk. Symlinks are never followed. System paths,
   caches, `.git`, `node_modules`, the Trash, `dupes-found` and user exclusions are skipped.
   Online-only cloud placeholders are skipped without reading them. Each file becomes a
   `FileEntry` (path, size, device, inode, link count, times, mode, category).
2. **Drive check** (`paths::drive_kind`). Spinning disks and network shares get two readers and
   on-disk read order (FIEMAP); SSDs use every core. Scans run at low CPU and idle I/O priority.
3. **Exact matching** (`exact.rs`). Size buckets → collapse hardlinks (same device + inode) →
   xxHash3 of head, middle and tail → full BLAKE3 only for files that still collide.
4. **Similarity** (`similar/`), per enabled mode, reading through the fingerprint cache:
   photo, audio, video, document and name detectors.
5. **Grouping** (`engine.rs`). Similar clusters become groups; exact sets inside them are
   labelled; exact groups not absorbed by a similar group are added; duplicate folders are
   derived from exact groups.
6. **Keepers** (`rules.rs`). Ordered rules pick the file to keep in each group. Protected files
   always win. Auto select never marks a RAW's companion JPEG or a name-only group.
7. **Plan** (`plan.rs`). `build_plan` turns a selection into operations and enforces the
   invariants: one copy per group survives, protected files are never touched, only identical
   files may be deleted/linked/cloned, moves stay on their own drive.
8. **Execute** (`exec.rs`). Every operation is journalled before the file changes; each file is
   re-checked just before it is touched; moves write a `MANIFEST.jsonl`; `undo` reverses a batch,
   including one interrupted by a crash.

---

## 5. Scanning in detail

### 5.1 The walker (`scan.rs`)

Input: `ScanOptions { roots, excludes, min_size, max_size, categories, include_hidden,
follow_symlinks, stay_on_filesystem, ... }`.

Behavior:

- **Roots.** Each root is canonicalized. Nested roots are handled so a file reachable from two
  roots is listed once, under the deepest root. If the same folder is given twice (for example
  once normal and once protected), it is scanned once and **protected wins**.
- **Symlinks** are never followed by default; a symlink is neither reported as a duplicate nor
  treated as its target. (`follow_symlinks` exists in the model but the shipped front ends leave
  it off; the walker tracks visited `(dev, ino)` to avoid loops if it is enabled.)
- **Directory traversal** is parallel with rayon. `stay_on_filesystem` prevents crossing into
  another device from a root.
- **Hidden entries** (names starting with `.`) are skipped unless `include_hidden`.
- **Hard-coded system paths** `/proc`, `/sys`, `/dev`, `/run`, `/boot`, `/snap`, `/lost+found`
  are never scanned.
- **User exclusions** are glob patterns matched against the full path. A bare name such as
  `node_modules` also matches `**/node_modules`. The default list is:

  ```text
  **/.git
  **/node_modules
  **/.cache
  **/.local/share/Trash
  **/.Trash-*
  **/dupes-found
  *.part
  *.crdownload
  ```

- **Size filters.** `min_size` defaults to 1024 bytes and is clamped to at least 1. `max_size`
  is optional.
- **Cloud placeholders** are skipped without opening them: a file with zero allocated blocks
  (`st_blocks == 0`) and a size above 4096, or a name ending in `.nextcloud`, `.owncloud` or
  `.icloud`. The count is reported as a note.
- **Type detection** in the walker uses the extension only, so listing a folder opens no file
  (on a NAS, opening a file costs 10–50× a `stat`). The first 68 bytes are read only for a file
  whose extension gives no type (`Other`), and only when the scan filters or analyzes by type.
  Exact candidates are re-typed from their first bytes during the partial hash, which reads them
  anyway, and the type is cached with the partial hash. Magic bytes win over the extension
  (`category.rs`). A zip container is `Ebook` only when its first entry is
  `application/epub+zip`; other zip-based formats fall back to the extension.
- **Progress** is reported as files and bytes found during the walk.

The walker returns `(Vec<FileEntry>, Vec<(PathBuf, String)>)`; errors are reported, never silently
swallowed.

### 5.2 Drive awareness and I/O scheduling (`paths.rs`, `engine.rs`)

`paths::drive_kind` classifies a root as `Ssd`, `Hdd`, `Network` or `Unknown`:

- Network/FUSE filesystems are detected by `statfs` magic (NFS, SMB/CIFS, FUSE, Ceph, AFS).
- Otherwise `/sys/dev/block/<maj>:<min>/queue/rotational` (or the parent disk's queue) decides
  HDD vs SSD.

If any root is HDD or Network and the caller did not set `threads`, the scan uses **two worker
threads**. For HDDs it also enables `disk_order`, which sorts the files that must actually be
read by their first physical extent (FIEMAP), so the head sweeps the disk once. Cached files are
not reordered because they cost no I/O.

When `low_priority` is set (the GUI always sets it, and `scheduled-check` does), workers call
`nice(10)` and set the idle I/O class. Progress updates are throttled to about 20 per second in
the GUI.

### 5.3 Exact detection (`exact.rs`)

The pipeline is deliberately cheap before it is thorough:

1. **Size buckets.** Files with a unique size cannot have a duplicate, so they are never read
   at all (see type detection above) and never hashed.
2. **Inode collapse.** Paths that share `(device, inode)` are hardlinks to the same data. They
   are recorded in `scan.already_linked` and one representative per inode goes forward. The
   planner separately skips a hardlink of its keeper with a warning, because removing it frees
   no space while other links exist.
3. **Partial hash.** xxHash3 over:
   - the first 4096 bytes;
   - a 4096-byte block at `size / 2` when `size > 1 MiB`;
   - the last 4096 bytes.

   Files of at most 12 KiB are hashed whole. Only files that share `(size, partial hash)` go on.
4. **Full hash.** BLAKE3 for partial collisions. Files of 64 MiB or more use
   `update_mmap_rayon` so hashing is parallel and memory-mapped. `posix_fadvise` marks reads
   sequential and then drops the pages from the cache so the user's working set survives.
5. **Grouping.** Files with the same full hash form an exact group. A group is expanded back to
   every path of every inode it contains.

`files_identical(a, b)` is a streaming byte comparison used by later safety checks. Truncated or
changed files simply do not compare equal.

Partial hashes, full hashes and media facts are cached (see §11).

### 5.4 Photo similarity (`similar/photo.rs`)

Fingerprint:

- Decode with the built-in `image` codecs. RAW formats use the largest embedded JPEG preview
  found in the first 64 MiB. HEIC/HEIF/AVIF are decoded through `heif-dec`/`heif-convert`, with
  FFmpeg as a fallback; mislabelled HEIC/AVIF files also fall back.
- Read EXIF for orientation, capture time and metadata-field count.
- Downscale early to at most 512 px, apply EXIF rotation, convert to grayscale.
- **pHash**: 64-bit DCT perceptual hash from a 32×32 grayscale image. The DCT-II is separable and
  computed only for the low-frequency 8×8 block; bits are thresholded at the median of the 63 AC
  coefficients.
- **dHash**: 64-bit difference hash from a 9×8 grayscale image (horizontal neighbour comparison).
- Both hashes again for the seven other orientations (`TURNS`: mirrored, rotated 90°/180°/270°,
  and the mirror image of each), so a copy turned or mirrored without an EXIF tag to undo it
  still matches.
- **Detail hash**: 256-bit DCT hash from a 64×64 grayscale image (16×16 low-frequency block),
  for all eight orientations. Checked last, it tells apart photos that only share a layout, such
  as two filled-in copies of one printed form. The print is 392 bytes.
- **Sharpness**: variance of a 3×3 Laplacian over a grayscale copy of at most 256 px. Higher is
  sharper; used to pick the best frame of a burst.
- Media facts: pixel dimensions, lossless status by extension, capture time, metadata fields.

Clustering:

- A BK-tree over 64-bit upright pHashes finds candidates within `thresholds.photo_phash`
  (Hamming), queried with each photo's upright pHash and its seven turned ones.
- A pair links when the pHash distance is within the threshold **and** the dHash distance is
  within `photo_dhash` **and** the detail-hash distance is within `photo_detail` (all in the same
  orientation) **and** the aspect ratios differ by no more than 5% (width and height swapped for a
  quarter turn).
- A RAW and the JPEG/HEIC saved beside it (same folder, same stem, one RAW and one non-RAW) are
  explicitly blocked from linking: they are one shot, not duplicates.
- Groups are stars, not chains (`hashing::star_clusters`): the photo with the most matches becomes
  a centre and takes the photos it matches directly, then the next. Every member matches its
  centre, so a run of small differences can no longer join unrelated photos. The group score is
  `100 − max_phash_distance_to_centre × 100 / 64`.

Defaults: `photo_phash = 6`, `photo_dhash = 10`, `photo_detail = 50` (of 256). Measured with
`scripts/eval_photos.py` on 64 real photos × 14 edits, the detail check removed two thirds of the
false pairs (402 → 135) at the cost of some cropped (17% → 6%) and framed (20% → 13%) copies;
Loose (`70`) keeps more of those.

### 5.5 Music similarity (`similar/audio.rs`)

Fingerprint:

- Tags are read with `lofty`: duration, bitrate, lossless by extension, title, artist, metadata
  field count.
- `fpcalc -raw -length 120` produces a Chromaprint raw fingerprint when available.
- A normalized `artist|title` key is built as a fallback. A MusicBrainz recording id in the tags
  (at least 32 characters) replaces the key with `mbid:<id>` and is exposed in `MediaInfo.mbid`.
- If there is neither a fingerprint nor tags, the file is reported as unanalyzable.

Similarity:

- Raw fingerprints are compared at time offsets from −80 to +80 (roughly ±10 s at 8 items/s).
  For each offset with at least 40 overlapping items, similarity is
  `1 − differing_bits / (n × 32)`.
- The best similarity is rescaled so random prints (≈0.5) become 0 and a perfect match becomes 1.
- Without fingerprints, an identical tag key scores 0.9.
- Files are only compared when their durations differ by at most
  `thresholds.audio_duration_s` (3 s by default).
- A pair links at `audio_similarity` (0.85 by default); the group score is the lowest link
  similarity × 100.

### 5.6 Video similarity (`similar/video.rs`)

Fingerprint:

- `ffprobe` reads duration, dimensions and bitrate; without a positive duration the file is
  reported as unanalyzable.
- FFmpeg decodes one frame at ten positions: `t = duration × (0.05 + 0.1 × i)` for `i = 0..9`.
  Each frame is scaled to 32×32 grayscale and reduced to a 64-bit pHash.
- Fewer than five decoded frames is an error; 5–9 frames are allowed.

Clustering:

- Files are sorted by duration. A pair is only considered while the relative duration difference
  is within `video_duration_ratio` (0.02 by default).
- A pair links when at least `ceil(video_frames × n / 10)` of the `n` common frames are within
  `video_frame_distance` Hamming distance (`video_frames = 8`, `video_frame_distance = 8` by
  default).
- The group score is the minimum fraction of matching frames × 100.

### 5.7 Document and ebook similarity (`similar/docs.rs`)

Text extraction by extension:

| Extension | Method |
| --- | --- |
| `txt`, `md`, `markdown`, `csv`, `tex`, `rtf` | Read up to 400k characters; RTF drops control words. |
| `html`, `htm` | Strip tags and decode common entities. |
| `docx` | Read `word/document.xml` from the zip, strip tags. |
| `pptx` | Read `ppt/slides/slide*`, strip tags. |
| `odt`, `odp`, `ods` | Read `content.xml`, strip tags. |
| `epub` | Read `.opf` (title, author, ISBN) plus `.xhtml`/`.html` text. |
| `mobi`, `azw`, `azw3`, `prc` | PalmDOC decompression, EXTH metadata, DRM/HUFF-CDIC refused explicitly. |
| `pdf` | `pdftotext -q -enc UTF-8`, read until it has `SPAN_WORDS` words, then stopped; missing tool is reported. |
| `cbz` | Comic pages: one 64-bit pHash per page. |

Fingerprint:

- Normalize words (alphanumeric runs, lowercased) and keep the first `SPAN_WORDS` (20,000), so every
  format of a long document (PDF, its text export, an EPUB) is compared on the same span.
- Build word **3-shingles** and a 128-permutation MinHash signature. Permutations are cheap
  mixes of an xxHash3 base rather than 128 independent hash functions.
- ISBN, normalized title and author are kept as strong metadata.

Clustering:

- **ISBN** links any two items that share it with a score of 99.
- **CBZ** links when the share of pages with a pHash match (distance ≤ 8) is at least
  `min(doc_jaccard, 0.9)`, and the page counts do not differ by more than 20%.
- **Text** uses LSH: 32 bands × 4 rows over the 128 MinHash values. Candidate pairs are verified
  with MinHash Jaccard ≥ `doc_jaccard` (0.80 by default), or `≥ 0.6` when title
  Jaro-Winkler ≥ 0.92 and authors are compatible.
- Items with fewer than 20 words are skipped (unless they have an ISBN).
- Groups are stars around a centre that each member matches directly, as for photos. The group
  score is the lowest member-to-centre score (Jaccard estimate × 100, or 99 for an ISBN match).

### 5.8 Similar name detector (`engine.rs`, `rules::normalized_name`)

This is a review aid, not evidence of duplication. A normalized key is built from the file name:

- lowercase, split on `_`, `-`, `.`;
- remove copy/final/new/old/backup/edit markers and version markers;
- remove bracketed counters such as `(1)` and `[2]`;
- drop trailing short numbers;
- append `|<extension>`.

Examples: `Report (1).pdf`, `report_final.PDF` and `Copy of report.pdf` all normalize to
`report|pdf`.

Name groups are created only when:

- the key has at least four alphabetic characters;
- the group has 2–25 files;
- no existing content group already contains all its files.

Name groups always have detector `"name"` and score 60, are never auto-selected, and are excluded
from the reclaimable-space total.

### 5.9 Grouping and scores (`engine.rs`)

- Similar clusters re-attach every hardlinked path and the full exact set of every member.
- A cluster that is only one exact set is dropped; it is already an exact group.
- Exact groups that were absorbed into a similar group are not emitted separately.
- Groups made only of protected files are removed; there is nothing to act on.
- Groups are sorted by reclaimable bytes (`sum(size) − max(size)`) descending, then numbered.
- `Group.score` is 100 for exact, otherwise the detector's minimum link similarity.
- `Group.exact_sets` maps members to an exact-set id: `0` means no exact twin inside the group;
  a positive id means those members are byte-identical. This lets the UI say "identical copy"
  and lets the planner allow delete/link actions only on that subset.

`ScanResult.reclaimable()` sums `sum(size) − max(size)` over all groups except name-only groups.

### 5.10 Duplicate folders (`engine.rs::find_duplicate_folders`)

Only exact groups are used.

- Each file gets an identity: its exact-group index, or "unique" if it has no exact twin.
- For every folder from each file up to (and including) the scan root, accumulate:
  - two order-free sums of hashed identities (`s1`, `s2`), so names and layout do not matter;
  - file count `n`;
  - total bytes;
  - a `unique` flag.
- A folder with any unique file, no files, or zero bytes cannot be a duplicate folder.
- Folders with the same `(s1, s2, n, bytes)` signature form a candidate group.
- A folder nested inside another member is removed from its group (that is the same content seen
  twice, not a copy).
- A group whose folders all sit inside folders of another duplicated group is dropped; the larger
  folders already cover them.
- Results are sorted by reclaimable bytes (`bytes × (dirs − 1)`) descending.

### 5.11 Notes, errors and partial results

`ScanResult` carries:

- `notes`: actionable messages such as a missing external tool, skipped cloud placeholders, or a
  cancelled scan;
- `errors`: `(path, message)` pairs for files that could not be read or analyzed;
- `stats`: files seen, bytes seen, size candidates, partial/full hashes, bytes hashed, cache hits,
  analyzed media, elapsed milliseconds.

A cancelled scan returns partial results with a note; it does not fail.

---

## 6. Core data model (`model.rs`)

Key types:

| Type | Meaning |
| --- | --- |
| `Category` | `Document`, `Ebook`, `Photo`, `Video`, `Music`, `Other`. |
| `Root` | A folder to scan, plus `reference` (protected) flag. |
| `Modes` | Booleans `exact`, `photos`, `music`, `videos`, `documents`, `names`. |
| `Thresholds` | Detector thresholds (see table below). |
| `ScanOptions` | Roots, excludes, size bounds, categories, hidden/symlink/filesystem flags, modes, thresholds, cache path, threads, low-priority and disk-order flags. |
| `FileEntry` | Path, size, `dev`, `ino`, `nlink`, `mtime_ns`, `ctime_ns`, `mode`, category, protected flag, root index, `MediaInfo`, cloud checksums. |
| `MediaInfo` | Width, height, duration, bitrate, lossless, title, artist, capture time, metadata-field count, sharpness, MusicBrainz id. |
| `MatchKind` | `Exact` or `Similar`. |
| `Group` | Kind, score, category, member file indices, exact-set ids, detector name. |
| `FolderGroup` | Duplicate folder paths plus file count and bytes per folder. |
| `ScanResult` | Roots, files, groups, already-linked inode sets, errors, notes, stats, duplicate folders. |
| `Selection` | `marked: Vec<bool>` per file, `keeper: Vec<usize>` per group. |
| `Rule` | One keeper rule. |
| `Action` | `MoveTo(PathBuf)`, `Trash`, `Delete`, `Hardlink`, `Symlink`, `Reflink`. |
| `Plan` | Action, batch name, validated `PlanOp`s, total bytes, warnings, destination roots. |
| `PlanOp` | File/group indices, source, keeper, exact flag, size, mtime, inode, mode, optional destination, cloud checksums. |

### Default thresholds

| Field | Default | Meaning |
| --- | --- | --- |
| `photo_phash` | 6 | Max pHash Hamming distance for photos. |
| `photo_dhash` | 10 | Max dHash Hamming distance for photos. |
| `photo_detail` | 50 | Max 256-bit detail-hash Hamming distance for photos. |
| `audio_similarity` | 0.85 | Min acoustic similarity for music. |
| `audio_duration_s` | 3.0 | Max duration difference for music. |
| `video_duration_ratio` | 0.02 | Max relative duration difference for videos. |
| `video_frames` | 8 | Frames of 10 that must match. |
| `video_frame_distance` | 8 | Max Hamming distance per video frame. |
| `doc_jaccard` | 0.80 | Min Jaccard similarity for documents. |

The GUI's **Similarity** setting maps to:

| Setting | Changes |
| --- | --- |
| Strict | `photo_phash=3`, `photo_dhash=6`, `photo_detail=40`, `audio_similarity=0.92`, `doc_jaccard=0.9`, `video_frames=9` |
| Balanced | Defaults |
| Loose | `photo_phash=10`, `photo_dhash=14`, `photo_detail=70`, `audio_similarity=0.75`, `doc_jaccard=0.7`, `video_frames=7` |

### Serialized reports

`ScanResult` derives `Serialize`/`Deserialize`. `deduper scan --json FILE` writes the full result
pretty-printed; `--format json` writes it to stdout. Field names are the Rust names in
`snake_case` (for example `options_roots`, `files`, `groups`, `stats`, `reclaimable` is a method
and is therefore not serialized).

---

## 7. Keeper rules and selection (`rules.rs`)

### How a keeper is chosen

`choose_keeper(group, files, rules)`:

1. If any group member is in a protected folder, only protected members are candidates.
2. Rules are tried in order. For each rule, the best score among the remaining candidates is
   computed and only candidates with that score survive. The first rule that distinguishes the
   candidates therefore decides.
3. `HighestQuality` is skipped for exact groups, because the content is identical.
4. The final tie-break is the alphabetically smallest path, so results are deterministic.

### Rules

| Rule | Score |
| --- | --- |
| `PreferPath(p)` | Path starts with `p` → 1. |
| `AvoidPath(p)` | Path starts with `p` → −1. |
| `HighestQuality` | `(pixels << 48) + (lossless << 44) + (bitrate << 16) + sharpness`. |
| `RichestMetadata` | Number of non-empty metadata fields. |
| `Oldest` | Negative mtime. |
| `Newest` | mtime. |
| `ShortestPath` | Negated (component count × 10,000 + path length). |
| `NoCopyMarkers` | −1 when the name looks like a copy. |
| `Largest` | File size. |

`has_copy_marker` recognizes `copy of`, ` - copy`, `_copy`, `(copy`, ` copy`, `kopie`, `副本`,
and names ending in a parenthesized number such as `IMG_1 (1).jpg`.

### Default rules

1. Avoid files under `~/Downloads`
2. Avoid files under `~/.cache`
3. Avoid files under `/tmp`
4. Highest quality
5. Richest metadata
6. Oldest
7. Shortest path
8. Name without copy markers

### Auto select

`auto_select(result, rules, include_similar)`:

- picks a keeper for every group;
- marks every other member, except:
  - protected files;
  - hardlinks of the keeper (same `dev` + `ino`);
  - the keeper's RAW companion (same folder and stem, one RAW and one non-RAW);
  - members of similar groups, unless `include_similar` is true;
  - every name-only group, always.

`Selection::empty` starts with no files marked and the first member as keeper. `mark_group`
recomputes the marks for one group when a keeper changes.

`region` semantics in the planner: a file may be permanently deleted, hardlinked, symlinked or
reflinked only if it is byte-identical to the keeper. For an exact group that is always true. For
a similar group it is true only when the file and the keeper belong to the same non-zero exact
set.

---

## 8. Safety model (`plan.rs`, `exec.rs`)

### Invariants enforced by `build_plan`

1. **Every group keeps at least one file.** If every member is marked, the plan is refused.
2. **The keeper is never marked.** If it is, the plan is refused.
3. **Protected files are never changed.** A marked file in a `reference` root is refused.
4. **System folders are refused.** Paths under `/usr`, `/etc`, `/boot`, `/bin`, `/sbin`, `/lib`,
   `/lib64`, `/opt`, `/var`, `/srv`, `/root`, `/snap`, `/proc`, `/sys`, `/dev`, `/run` are
   refused unless `allow_system` is explicitly true (the shipped front ends never set it).
   Removable drives mounted under `/run/media` are allowed.
5. **Only identical content may be deleted or replaced by links/clones.** Delete, hardlink,
   symlink and reflink require byte identity with the keeper, as described above.
6. **Hardlinks and clones must stay on one filesystem.** Hardlink and reflink are skipped with a
   warning across devices.
7. **A file that is a hardlink of its keeper is skipped with a warning.** Removing it would free
   no space.
8. **Moves stay on the file's own drive.** Files on the chosen destination's device go under the
   chosen `dupes-found`; files on another device go under
   `<that drive's mount point>/dupes-found`, so the move is a rename, never a copy. If that mount
   is read-only, they fall back to the chosen folder with a verified copy and a warning.
9. **The destination cannot be inside a file being moved.**
10. **Warnings are surfaced, not hidden.** Files with extra hardlinks outside the scan, and files
    on snapshotting filesystems (btrfs, ZFS, bcachefs), produce warnings because the space may
    not come back.

`Plan.warnings` is advisory; `build_plan` returns an error only for the invariants above.

### Hard links and symlinks

- Hardlinks to the same inode are collected in `ScanResult.already_linked` and one representative
  is used for hashing. A hardlink of a group's keeper is skipped by the planner with a warning,
  since removing it frees no space.
- Symlinks are never scanned as files and never treated as duplicates of their target.
- `Action::Hardlink` replaces a copy with another name for the keeper. Editing either path
  changes the data seen through both.
- `Action::Symlink` replaces a copy with a symlink to the keeper. The CLI exposes it; the GUI's
  action menu does not.
- `Action::Reflink` replaces a copy with a `FICLONE` copy-on-write clone of the keeper. It keeps
  the original mode and mtime, and remains an independent file for editing. It fails cleanly on
  filesystems without clone support.

### Re-check before touching

`exec::execute` calls `unchanged(op)` before every operation:

- `symlink_metadata` must succeed and the path must still be a regular file;
- size must match `op.size`;
- mtime (seconds + nanoseconds) must match `op.mtime_ns`;
- inode must match `op.ino`;
- the keeper must still exist and be a regular file.

For delete, hardlink, symlink and reflink it additionally runs `files_identical(src, keeper)`
immediately before acting. Anything that changed since the scan is skipped and reported.

### Permanent delete

- **CLI:** `--action delete --execute` removes files after the checks above. It cannot be undone.
  Bad batches are not reversible by `undo`; the command says so.
- **GUI:** a delete plan is first executed as a move into
  `~/.local/share/deduper/pending-delete/` (the staging folder). The batch is marked `staged`.
  A toast gives 15 seconds to press Undo. If the toast is dismissed or its timer expires,
  `finish_staged` empties the staged files (again checking each keeper) and records the batch as
  `delete`. If the app closes during the window, the batch stays `staged` and is finished on the
  next start. Deleting more than 100 files or more than 10 GB requires typing `DELETE`.

---

## 9. Execution, journal and undo (`exec.rs`)

### Action semantics

| Action | What happens | Undo |
| --- | --- | --- |
| `MoveTo` | Rename to `<dupes-found>/<batch>/<absolute path without leading />`. Cross-device fallback is a verified copy + unlink. Writes `MANIFEST.jsonl`. | Move back; empty batch folders and manifest are pruned. |
| `Trash` | Freedesktop Trash. Home Trash if same device, otherwise `$topdir/.Trash-$uid`. Writes a `.trashinfo` file. | Move back and delete the `.trashinfo`. |
| `Delete` | Byte-verify against keeper, then `remove_file`. | Not undoable in the CLI. GUI staging gives a 15 s cancel window. |
| `Hardlink` | Create a temporary hardlink to the keeper, then rename it over the source. | Recreate an independent copy with the original mode and mtime. |
| `Symlink` | Create a temporary symlink to the canonical keeper, then rename it over the source. | Recreate an independent copy with the original mode and mtime. |
| `Reflink` | `ioctl(FICLONE)` from keeper to a temp file, copy mode and mtime, rename over the source. | Recreate an independent copy with the original mode and mtime. |

`move_file` refuses to overwrite an existing destination. Across filesystems it copies to a
temporary name, preserves mode and mtime, syncs, verifies byte identity, then renames and unlinks
the source.

### Batch naming and destinations

`plan::batch_name()` produces `YYYY-MM-DD_HHMMSS` in local time. A move destination is
`<dupes-found>/<batch>/<absolute source path with the leading slash removed>`, so the original
layout is obvious and names cannot collide.

For multi-drive moves, `Plan.dest_roots` holds one batch folder per drive. The journal's
`batch.dest` column stores them newline-separated.

One `MANIFEST.jsonl` is written per batch folder. Each line contains:

```json
{"original":"/home/u/Pictures/a.jpg","moved_to":"/home/u/dupes-found/2026-12-01_101500/home/u/Pictures/a.jpg","keeper":"/home/u/Library/a.jpg","size":123456,"mtime_ns":1700000000000000000,"mode":33188,"exact":true}
```

Cloud moves write the same idea with checksums instead of mode/mtime.

### Journal schema

`~/.local/share/deduper/journal.db` (SQLite, WAL, `synchronous=FULL`):

```sql
CREATE TABLE batch(
  id INTEGER PRIMARY KEY,
  created INTEGER,          -- Unix seconds
  action TEXT,              -- move, trash, delete, hardlink, symlink, reflink, cloud-move
  dest TEXT,                -- newline-separated batch roots, or NULL
  state TEXT,
  bytes INTEGER
);

CREATE TABLE op(
  batch INTEGER,
  seq INTEGER,
  src TEXT,
  dst TEXT,
  keeper TEXT,
  size INTEGER,
  mtime INTEGER,
  mode INTEGER,
  state TEXT,
  error TEXT,
  exact INTEGER DEFAULT 0,
  PRIMARY KEY(batch, seq)
);
```

Batch states: `running`, `done`, `partial`, `interrupted`, `undone`, `partially undone`,
`staged`, `emptied`, `partially emptied`.

Op states: `pending`, `done`, `failed`, `undone`, `emptied`.

On open, any batch still marked `running` is changed to `interrupted`. That is how a crash or
power cut is detected.

### Crash recovery

- Each op is inserted as `pending` **before** the file is touched and updated to `done`/`failed`
  after.
- A crash between a move and its journal update leaves an op `pending` with the file at its
  destination. `undo` also looks at pending move ops: if the source is missing and the destination
  is a file, it moves the file back and marks the op `undone`.
- `tests/safety.rs` and the CLI e2e suite exercise this with `DEDUPER_TEST_CRASH_AFTER=N`, which
  aborts the process after N successful files.

### Undo

`exec::undo(journal, batch_id)`:

- `move` and `trash`: move each file back. Refuses if something now exists at the original path,
  or if the file is gone from dupes-found/Trash. For Trash, also removes the `.trashinfo`.
- `hardlink`, `symlink`, `reflink`: copy the keeper to a temporary file, restore the original
  mode and mtime, sync, rename into place.
- `delete`: refuses (`permanent deletes cannot be undone`).
- On full success the batch becomes `undone`. Otherwise `partially undone` with per-file reasons.
- A fully undone move removes now-empty batch folders and the manifest, but never a file of the
  user's.

`last_undoable` picks the newest batch in `done`, `interrupted`, `partial` or
`partially emptied` state whose action is not `delete`.

### Emptying dupes-found (`empty-old`)

`Journal::stale_batches(days)` selects move and `cloud-move` batches older than `days` (default 30,
overridable with `DEDUPER_STALE_DAYS`) whose state is `done`, `partial`, `interrupted` or
`partially undone` and which still have files in dupes-found.

`empty_batch` deletes each moved file only while:

- the keeper still exists and is a regular file; and
- for ops recorded as exact, the file is still byte-identical to the keeper.

Other files are kept and reported. Empty directories are pruned up to the batch folder. The batch
becomes `emptied` or `partially emptied`. This is what guarantees that emptying can never remove
the last copy of something.

### Tidy up (`tidy.rs`)

`tidy::find(options)` walks the non-protected roots with the same exclusions as a scan and reports:

- **empty folders**: the top-most folder whose whole subtree is empty (hidden/ignored entries
  count as content, so a folder is never called empty while something unchecked is inside);
- **empty files**: regular files of zero bytes;
- **broken links**: symlinks whose target does not resolve.

`tidy::trash(items, journal)` re-checks each item (`still()`), then moves it to the Trash as one
journalled `trash` batch, so it can be undone.

---

## 10. Cloud drives (`cloud.rs`)

Deduper supports any rclone remote. A cloud path is written the rclone way, `remote:folder`.
Mixing cloud paths and local paths in one scan is refused because local files have no provider
checksums to compare with.

### Listing

- `rclone lsjson -R --hash --files-only --no-mimetype --fast-list <root>` lists files.
- For a `local`-type remote, which stores no checksums, Deduper asks rclone for `md5` only, so
  each file is read once.
- Each file's hashes become strings such as `sha1:<hex>`, `md5:<hex>`, `quickxor:<hex>`.
  Preferred order: SHA-256, SHA-1, MD5, QuickXor, Dropbox content hash, Whirlpool, CRC32.
- Google Docs, Sheets and Slides have no size or checksum and are skipped with a note.
- Files without any checksum (for example encrypted remotes) are skipped with a note.
- Zero-byte files, files below `min_size`, files above `max_size`, hidden components (unless
  `include_hidden`) and components named `dupes-found` are skipped.
- Cloud files get a synthetic device value derived from the remote name and sequential inode
  values, so the rest of the model works unchanged.

### Grouping

- Files are unioned when they share a size **and** any identical checksum string. This handles
  drives that expose different checksum types for different files.
- Only exact groups are produced. Similar detectors need local files.
- Duplicate folders are computed from the same exact groups.

### Clean-up

- The only allowed action is `MoveTo`.
- A file moves server-side to `<scanned root>/dupes-found/<batch>/<path inside root>`.
- Before moving, Deduper re-lists the file's folder (once per folder), and verifies:
  - the source still has the same size and a shared checksum;
  - the keeper still exists with the same size and a shared checksum;
  - nothing exists at the destination.
- Operations are journalled as batch action `cloud-move`.
- A `MANIFEST.jsonl` is written with `rclone rcat`.
- Undo moves files back with `rclone moveto`. Emptying uses `rclone deletefile`, each file only
  while its keeper has the same checksum. Empty batch folders are removed with `rclone rmdirs`.
- Cloud files are not re-listed when a saved review is refreshed; they are re-checked when acted
  on.

### Connecting

`cloud::remotes()` parses `rclone listremotes --long`. `cloud::connect(name, kind)` runs
`rclone config create NAME TYPE`, which opens the provider's sign-in page in the browser. The
supported provider list shown in the app is Google Drive, OneDrive, Dropbox, Box, pCloud and MEGA.
MEGA signs in with email/password and is configured with `rclone config` in a terminal. Some
distribution builds (including Ubuntu's) omit the MEGA backend; `supports(kind)` checks before
offering it. `DEDUPER_RCLONE` can point at an alternative rclone binary.

---

## 11. Fingerprint cache (`cache.rs`)

Location: `$XDG_CACHE_HOME/deduper/fingerprints.db` (default
`~/.cache/deduper/fingerprints.db`). Temporary files for HEIC conversion live under
`~/.cache/deduper/tmp/`.

### Schema

```sql
CREATE TABLE fp(
  dev INTEGER,
  ino INTEGER,
  size INTEGER,
  mtime INTEGER,     -- nanoseconds
  ctime INTEGER,     -- nanoseconds
  kind INTEGER,
  ver INTEGER,
  value BLOB,
  seen INTEGER,      -- Unix seconds, last refresh
  PRIMARY KEY(dev, ino, size, mtime, ctime, kind)
);
```

Cache kinds:

| Kind | Value |
| --- | --- |
| `Partial` | 1 |
| `Full` | 2 |
| `Photo` | 3 |
| `Audio` | 4 |
| `Video` | 5 |
| `Doc` | 6 |
| `Media` | 7 (`MediaInfo` as JSON) |

### Behavior

- The key includes `device`, `inode`, `size`, `mtime` and `ctime`. A changed file therefore gets a
  new key and a stale row can never be served.
- Each row carries the version of its kind: `DOC_VERSION` (`4`) for documents, `PHOTO_VERSION`
  (`8`) for photos, `ALGO_VERSION` (`3`) for everything else. Rows with another version are ignored and pruned. Bump the one that
  matches the fingerprint that changed meaning (`ALGO_VERSION` re-analyzes everything), as
  `CONTRIBUTING.md` requires.
- `preload` loads every cached row for the scanned files in one pass.
- Writes are batched and flushed in one transaction. Rows not seen for 30 days are pruned. A row
  a scan reuses has its last-seen time refreshed when it is over 7 days old, so rows in use are
  kept without rewriting the cache on every scan.
- `MAX_ROWS` is 3,000,000. Above that, the least recently seen half is deleted and the database is
  vacuumed.
- `cache stats` reports row count and bytes (database + WAL). `cache clear` deletes all rows and
  vacuums.
- `--no-cache` (CLI) disables reading and writing; the GUI always uses the cache.

Clearing the cache is safe; the next scan reads files again.

---

## 12. Saved reviews, CSV, JSON and HTML (`saved.rs`, `report.rs`)

### Saved reviews

A saved review is JSON with:

```json
{
  "format": "deduper-review",
  "version": 1,
  "saved_at": 1795687200,
  "title": "Pictures, Downloads",
  "result": { "...": "ScanResult" },
  "selection": { "marked": [false, true], "keeper": [0] },
  "excluded": [12],
  "include_similar": false
}
```

- Saved under `~/.local/share/deduper/saved/<YYYY-MM-DD_HHMMSS>.json`, with `-2`, `-3`, … on
  collision. Writes are atomic (temp file then rename).
- `excluded` holds group keys. A group key is the smallest member index in its group
  (`saved::group_key`), which is stable within a result.
- `include_similar` records whether similar groups were being selected.

`SavedReview::refresh()` re-checks local files when a review is opened:

- files that are gone (or no longer regular files) leave their groups;
- groups that fall below two files are dropped;
- changed files are unmarked;
- a group whose keeper is gone or changed is excluded from selection;
- excluded groups remain excluded; cloud paths are skipped here.

`load(path)` also accepts:

- a plain `ScanResult` JSON (for example `deduper scan --json`), which gets the recommended
  selection;
- a CSV (by extension or by a header starting with `group`), which goes through `from_csv`.

### CSV

`report::to_csv_full(result, selection, excluded)` writes a header:

```text
group,kind,score,detector,path,size,mtime_ns,protected,width,height,duration_s,bitrate_kbps,category,checksums,keeper,selected,excluded
```

The last three columns are present only when a selection is supplied. `deduper scan --format csv`
always supplies the recommended selection.

`from_csv`:

- auto-detects `,`, `;` or tab by which appears most in the header line;
- requires only `group`, `path` and `size`; a hand-written sheet is valid;
- reads optional `kind`, `score`, `detector`, `mtime_ns`, `protected`, media columns, `category`,
  `checksums`, `keeper`, `selected`, `excluded`;
- accepts `true/yes/y/1/x` and a few localized forms as truthy;
- re-checks local paths on disk, so missing/changed files are caught by `refresh()`;
- refuses a CSV that mixes cloud and local files;
- infers roots: one per cloud remote, or the common parent folder for local files;
- rebuilds groups, selections and exclusions, keeping keeper/selected safety rules.

### HTML report

`report::to_html` writes a single self-contained HTML file with inline CSS, no scripts and no
external resources. It shows the reclaimable total, duplicate folders, each group, protected and
keeper badges, and strikes through files selected for removal.

### JSON

The JSON report is the serialized `ScanResult`. It is the most complete interchange format and is
what `deduper apply report.json` consumes.

---

## 13. Command-line reference (`deduper`)

The CLI is a dry run unless `--execute` is present. Scanning never changes files.

```text
deduper scan PATH... [options]                  find duplicates
deduper scan PATH... --action A [--execute]     find, auto-select and act
deduper apply FILE --action A [--execute]       act on JSON, saved review or CSV
deduper saved                                   list saved reviews
deduper undo [--last | BATCH_ID]                undo a batch
deduper history                                 list past batches (50)
deduper empty-old [--days N] [--execute]        empty old moved duplicates
deduper tidy PATH... [--execute]                empty folders/files, broken links -> Trash
deduper restore BATCH_FOLDER [--execute]        restore from MANIFEST.jsonl
deduper cloud [list]                            list rclone remotes
deduper cloud connect NAME TYPE                 sign in to a new drive
deduper cache [stats|clear]                     fingerprint cache
deduper scheduled-check                         weekly check (used by the timer)
deduper completions {bash|zsh|fish}             completion script
deduper --version
```

### Scan options

| Option | Meaning |
| --- | --- |
| `--ref PATH` | Protected folder: compared against, never changed. Repeatable. |
| `--mode LIST` | `exact`, `photos`, `music`, `videos`, `docs`, `names`, `all`. Comma-separated. Default `exact`. Aliases: `image/images`, `audio`, `video`, `documents/ebooks`. |
| `--min-size BYTES` | Ignore smaller files. Default 1024. |
| `--exclude GLOB` | Skip matching paths. Repeatable. |
| `--hidden` | Include hidden files. |
| `--no-cache` | Do not read or write the fingerprint cache. |
| `--threads N` | Worker threads. Default all cores, or 2 on HDD/network roots. |
| `--json FILE\|-` | Save the full report as JSON (`-` = stdout). |
| `--format text\|csv\|json` | Output format. Default text. CSV includes the recommended selection. |
| `--quiet`, `-q` | Only the summary line. |

### Action options

| Option | Meaning |
| --- | --- |
| `--action move\|trash\|delete\|hardlink\|symlink\|reflink` | What to do with selected files. |
| `--to DIR` | Destination for move. Default `~/dupes-found`; other drives use their own. |
| `--similar` | Also act on similar (not byte-identical) groups. |
| `--prefer PATH` | Keeper rule: prefer files under PATH. Repeatable. |
| `--avoid PATH` | Keeper rule: avoid keeping files under PATH. Repeatable. |
| `--keep RULE` | Extra keeper rule first: `oldest`, `newest`, `shortest`, `largest`, `quality`. |
| `--execute` | Really change files. Without it: dry run. |

`build_plan` still refuses delete/hardlink/symlink/reflink on similar files even when
`--similar` is set. Similar files can only be moved or trashed.

### Exit codes

| Code | Meaning |
| --- | --- |
| 0 | No duplicates / nothing to do / success. |
| 1 | Duplicates found, or a dry run that would have done something. |
| 2 | Error (bad arguments, unreadable input, refused plan). |
| 3 | Partial: some files skipped or failed. |

### Examples

```sh
# Find exact duplicates, with a protected library
deduper scan ~/Pictures ~/Downloads --ref ~/Pictures/Library

# Photos and music, dry run
deduper scan ~/Pictures ~/Music --mode photos,music

# Auto-select and move extras (dry run, then execute)
deduper scan ~/Music --mode music --action move --similar
deduper scan ~/Music --mode music --action move --similar --execute

# Report to JSON, then act on the report
deduper scan ~/Docs --json report.json
deduper apply report.json --action trash --execute

# CSV round trip through a spreadsheet
deduper scan ~/Photos --format csv > dupes.csv
# edit keeper/selected/excluded in the spreadsheet
deduper apply dupes.csv --action trash --execute

# Protected copy wins, least-nested copy kept
deduper scan ~/Downloads --ref ~/Library --keep shortest --action move

# Tidy, restore, history, undo
deduper tidy ~/Downloads --execute
deduper restore ~/dupes-found/2026-11-26_101500 --execute
deduper history
deduper undo

# Cloud
deduper cloud list
deduper scan gdrive:Photos --ref gdrive:Library --action move --execute
```

### How `apply` decides what to act on

1. If the file is CSV or contains `"format": "deduper-review"`, it is loaded as a saved review
   and refreshed against the disk.
2. If no `--prefer`, `--avoid`, `--keep` or `--similar` was given, the review's own selection and
   exclusions are used.
3. Otherwise the recommended/overridden selection is recomputed and the review's excluded groups
   are re-applied.
4. A plain `ScanResult` JSON gets the recommended selection; `--similar` and keeper rules apply.

A message reports files that went missing or changed since the review was saved.

---

## 14. Configuration

### CLI config: `~/.config/deduper/config.toml`

The CLI reads defaults from `$XDG_CONFIG_HOME/deduper/config.toml` for `scan`, `apply` and `tidy`.
Command-line options win.

```toml
mode = "exact,photos"
min_size = 4096
exclude = ["*.tmp", "Steam"]
ref = ["~/Pictures/Library"]
hidden = false
threads = 8
action = "move"
to = "~/dupes-found"
keep = "oldest"
similar = false
```

Details:

- `~` is expanded in paths.
- User excludes are **appended** to the command-line excludes.
- `ref` is used only when no `--ref` was given.
- `action` is used only when `--execute` was given and no `--action` was.
- `to`, `keep`, `similar`, `hidden` and `threads` fill gaps only when the flag was not given.

### GUI settings: `~/.config/deduper/settings.json`

Written atomically on scan start, preferences changes, sidebar toggle and window close. Keys:

| Key | Meaning |
| --- | --- |
| `roots` | `[[path, protected], ...]` |
| `mode` | Index into `Exact, Photos, Music, Videos, Documents, Deep`. |
| `min_size`, `max_size` | Size bounds (bytes). |
| `strictness` | `0` strict, `1` balanced, `2` loose. |
| `include_hidden` | Include hidden files. |
| `include_similar` | Also auto-select similar groups. |
| `action` | `0` move, `1` trash, `2` delete, `3` hardlink, `4` reflink. |
| `dest` | Move destination. |
| `excludes` | User skip patterns/folders. |
| `width`, `height` | Default window size. |
| `rules` | Custom keeper rules, omitted when they equal the defaults. |
| `profiles` | Named folder/option sets. |
| `view_grid` | Reserved; written as `false`. |
| `sidebar_hidden` | Sidebar hidden in wide windows. |

On first launch, if no settings exist, the app pre-fills `Pictures`, `Music`, `Videos`,
`Documents` and `Downloads` that exist under `$HOME`.

---

## 15. Desktop app reference

### Window structure

- Sidebar: six scan types (`Identical files`, `Photos`, `Music`, `Videos`, `Documents & ebooks`,
  `Deep scan`), then `Tidy up` and `History`.
- Header bar: sidebar toggle (F9), New Scan, window title, main menu.
- Main stack pages: `setup`, `scanning`, `results`, `history`, `tidy`.
- Main menu: Open Saved Results…, Save Results for Later, Preferences, Welcome Tour, User Manual,
  Keyboard Shortcuts, About Deduper.
- Below 760 sp the sidebar overlays the page; below 640 sp the manual collapses to one pane.

### Setup page (step 1)

- **Folders to scan** list with icon, path, a **Protected** switch and a remove button.
- **Add Folder…**, **Add Cloud Drive…**, **Profiles** (save/load/delete named setups).
- **Options**:
  - Ignore files smaller than: Any, 1 KB, 100 KB, 1 MB, 10 MB.
  - Ignore files larger than: No limit, 100 MB, 1 GB, 4 GB, 10 GB.
  - Similarity: Strict / Balanced / Loose.
  - Include hidden files and folders.
  - Skip folders and patterns: add a glob or pick a folder; remove per row. A plain folder path
    expands to the folder and `folder/**`.
- **Start Scan**. The note states scanning only reads files.
- If the list mixes cloud and local roots, a dialog asks which kind to scan; the list is unchanged.

### Scanning page (step 2)

Stages shown: Finding files → Grouping by size → Quick fingerprint → Full content hash →
Analyzing photos/music/videos/documents → Building groups. Pause/Resume and Cancel are available.
Cancelling returns partial results.

### Results page (step 3)

- Hero summary: reclaimable bytes, duplicate count, group count.
- Toolbar: filter by type, filter by path, thumbnail/list toggle, collapse-all, auto-select menu,
  select none, save for later, export/import.
- Group headers: number of files, type, extra bytes, `Identical` or `Similar (score%, detector)`,
  fold arrow, and "excluded from selection" when applicable.
- Rows: checkbox, KEEP/PROTECTED badges, path, size, date, media details.
- `J`/`K` or `N`/`P` move between groups; Space toggles the highlighted file; Left/Right fold or
  unfold the highlighted group; Menu or Shift+F10 opens the group menu.
- Group menu: **Exclude Group from Selection** / **Include Group in Selection**,
  **Compare Side by Side**.
- Preview pane: size, date, dimensions, duration, metadata; Open, Show in Folder, Keep This One,
  Compare Side by Side.
- Duplicate-folder banner: Review Folders → choose the keeper folder per group; copies in the
  others are selected.
- Bottom action bar: action dropdown, destination button (for move), spinner + summary, Fix
  Duplicates.
- Confirmation: summary, first 8 paths, free space per affected drive, warnings, and `DELETE`
  typing for large permanent deletes.

### History page

- **Saved for later** at the top: title, group count, selected count/bytes, Open, forget.
- Action batches: date, action, files, bytes, state, folders. Undo is offered for undoable
  batches. The folder button opens the batch folder.
- At startup, moved duplicates older than the stale threshold trigger an Empty / Remind Me Later
  prompt (the snooze lasts a week).

### Tidy page

Choose the folder roots already configured, pick empty folders / empty files / broken links,
Find, untick anything to keep, Move to Trash. One undoable batch.

### Preferences

- **Keeper Rules**: reorder, add (`Highest quality`, `Richest metadata`, `Oldest`, `Newest`,
  `Shortest path`, `Name without copy markers`, `Largest file`), `Prefer a Folder…`,
  `Avoid a Folder…`, remove, reset. Folder rules are inserted first; other rules are appended.
- **General**:
  - Weekly check: enables `deduper-check.timer` (systemd user). If the system units are absent,
    the app writes units to `~/.config/systemd/user/` pointing at the `deduper` next to the GUI.
  - Fingerprint cache: shows rows and size; Clear is safe.
- **Window**: the sidebar choice is remembered in wide windows.

### Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+N` | New scan |
| `Ctrl+Enter` | Start scan |
| `Ctrl+H` | History |
| `Space` | Select/unselect highlighted file |
| `J` / `K` (or `N` / `P`) | Next / previous group |
| `Left` / `Right` | Fold / unfold highlighted group |
| `Menu` or `Shift+F10` | Group menu |
| `Ctrl+E` | Compare side by side |
| `Ctrl+F` | Filter by path |
| `Ctrl+A` | Auto select |
| `Ctrl+Shift+A` | Select none |
| `Delete` | Fix duplicates |
| `Ctrl+S` | Save results for later |
| `Ctrl+O` | Open saved results |
| `F9` | Show/hide sidebar |
| `F1` | User Manual |
| `Ctrl+,` | Preferences |
| `Ctrl+?` | All shortcuts |
| `Ctrl+Q` | Quit |

### Weekly check

`data/systemd/deduper-check.{service,timer}` runs `deduper scheduled-check` weekly with a 6-hour
random delay, `Nice=19` and idle I/O. The command:

1. reads the GUI's `settings.json`;
2. scans its roots read-only at low priority;
3. compares `reclaimable` with `~/.local/share/deduper/last-check.json`;
4. sends a `notify-send` notification when the total grew by more than 50 MB;
5. writes the new total.

---

## 16. Files and locations

| Path | Purpose |
| --- | --- |
| `~/.config/deduper/config.toml` | CLI defaults. |
| `~/.config/deduper/settings.json` | GUI settings and profiles. |
| `~/.config/deduper/gui.json` | `empty_snooze_until`: when to ask again about old `dupes-found` files. |
| `~/.local/share/deduper/journal.db` | Action journal (undo, history). |
| `~/.local/share/deduper/saved/` | Saved reviews (`*.json`). |
| `~/.local/share/deduper/pending-delete/` | Staging folder for GUI permanent deletes. |
| `~/.local/share/deduper/last-check.json` | Last weekly-check reclaimable total. |
| `~/.cache/deduper/fingerprints.db` | Fingerprint cache. |
| `~/.cache/deduper/tmp/` | Temporary HEIC/AVIF conversion output. |
| `~/dupes-found/<batch>/` | Default move destination. |
| `<mount>/dupes-found/<batch>/` | Destination for files on another drive. |
| `<batch>/MANIFEST.jsonl` | Per-file original, destination, keeper and identity. |
| `~/.local/share/Trash/` | Home Trash (freedesktop layout). |
| `<mount>/.Trash-<uid>/` | Trash for files on another volume. |
| `/usr/share/deduper/manual.html` | Installed HTML copy of the manual, if packaged. |

All paths respect `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME` when set.

---

## 17. Build, test and packaging

### Requirements

- Rust 1.80 or newer.
- GTK 4.14+ and libadwaita 1.5+ for the desktop app.
- Optional runtime helpers:
  - `fpcalc` (Chromaprint) for acoustic music matching;
  - `ffmpeg` and `ffprobe` for video matching and HEIC fallback;
  - `pdftotext` (poppler) for PDF text;
  - `heif-dec`/`heif-convert` (libheif) for HEIC/AVIF photos;
  - `rclone` for cloud drives;
  - `notify-send` for weekly-check notifications.

No GStreamer is required; video previews use an FFmpeg still.

### Commands

```sh
make                 # cargo build --release
make test            # cargo test -p deduper-core (unit + safety invariants)
make e2e             # core tests, release build, CLI e2e, GUI e2e
make lint            # cargo fmt --check + clippy -D warnings
make install         # into ~/.local by default; PREFIX=... to change
make deb             # target/deb/deduper_<version>_amd64.deb
make rpm             # target/rpm/deduper-<version>-1.x86_64.rpm
make flatpak         # build and install for the user
make fixtures        # generated media library in /tmp/deduper-fixtures
make pot             # update the gettext template
```

`make install` installs the binaries, desktop file, metainfo, icons, systemd units, man page and
shell completions, and rewrites the service path to the chosen prefix.

### Tests

- `crates/deduper-core/tests/safety.rs`:
  - exact detection with hardlinks, symlinks and a same-size different-middle file;
  - refusal to remove the last copy or a protected file;
  - move/undo round trip, changed-file skipping, Trash and undo;
  - similar files cannot be permanently deleted or linked;
  - copy-marker detection;
  - 80 randomized libraries with random selections/actions: every content survives, protected
    folders are unchanged, plans only contain exact destructive operations, and undo restores the
    library byte for byte.
- `crates/deduper-core/tests/saved.rs` and `cloud.rs`: saved-review refresh and cloud path logic.
- `tests/e2e/cli_e2e.py`: builds a fixture media library and runs the real binary for every scan
  mode and action, checking the disk afterwards.
- `tests/e2e/gui_e2e.py`: starts the app under Xvfb and drives it through the accessibility tree.
- `tests/e2e/run_all.sh`: the full sequence.

Useful test/dev environment variables:

| Variable | Effect |
| --- | --- |
| `DEDUPER_TEST_CRASH_AFTER=N` | Abort the process after N successful operations. |
| `DEDUPER_STALE_DAYS=N` | Change the `empty-old` threshold. |
| `DEDUPER_RCLONE=PATH` | Use a specific rclone binary. |
| `DEDUPER_E2E_VOL=PATH` | Second-volume library location for e2e. |
| `DEDUPER_AUTOSCAN=path1:path2` | Start the GUI with folders pre-added. |
| `DEDUPER_AUTOSCAN_START=1` | Start scanning immediately with `DEDUPER_AUTOSCAN`. |
| `DEDUPER_MODE=N` | Select sidebar mode N for autoscan. |
| `DEDUPER_NO_TOUR=1` | Suppress the first-run tour. |
| `DEDUPER_GRID=1` | Start results in grid view. |
| `DEDUPER_MEASURE=1` | Print widget minimum widths (debug). |

### Packaging

- **Debian/Ubuntu**: `scripts/build-deb.sh`; depends on GTK 4 / libadwaita and recommends the
  helper tools. Targets Ubuntu 24.04+ and Debian 13+.
- **Fedora/openSUSE**: `scripts/build-rpm.sh` and `packaging/rpm/`.
- **Flatpak**: `packaging/flatpak/dev.deduper.Deduper.yml`, GNOME 47 runtime, vendored crates via
  `scripts/flatpak-cargo-sources.py`.

---

## 18. Performance and resource use

Design choices that matter:

- A file with a unique size is never opened, unless its extension is unknown and the scan picks
  files by type.
- Partial hashing reads at most 12 KiB per candidate. A file of at most 12 KiB is read whole
  then, and its full hash is taken from that read.
- Full BLAKE3 runs only on partial collisions; files ≥ 64 MiB use multithreaded mmap hashing.
- `posix_fadvise` avoids polluting the page cache with scan reads.
- HDD and network roots use two readers; HDDs are read in physical on-disk order.
- Scans run at `nice(10)` and idle I/O priority, so the desktop stays responsive.
- Fingerprints are cached by `(dev, ino, size, mtime, ctime)`, so a second scan of unchanged files
  is much faster.
- The GUI plans and executes in worker threads; the window stays usable with a spinner.

Indicative measurements from the project sandbox (4 cores, virtual disk reported as spinning):

| Metric | Value |
| --- | --- |
| CLI binary | 7.7 MB (static Rust, stripped) |
| GUI binary | 8.0 MB (system GTK 4 / libadwaita) |
| 100,000 files / 3.5 GB, exact, first scan | 3.1 s, 75 MB peak RSS |
| Same tree re-scanned with cache | 1.2–1.6 s |

Treat these as ballpark figures, not guarantees. `scripts/bench.sh [FILES]` measures your machine;
`scripts/eval.py` measures detector precision/recall on a synthetic set (needs ImageMagick);
`scripts/eval_photos.py` and `scripts/eval_docs.py` measure recall per kind of edit and false
matches on your own photos and PDFs (Pillow, poppler-utils).

---

## 19. Extending Deduper

### Adding a file format to an existing detector

- **Category**: add the extension in `category.rs::by_extension`; add magic-byte detection in
  `by_magic` if the format is ambiguous.
- **Documents**: add the extension to the whitelist in `engine.rs`, then an extraction branch in
  `similar/docs.rs::extract`. Return `Err` for unsupported/DRM content rather than guessing.
- **Photos**: add decoding in `photo.rs::decode`; RAW extensions also belong in `category::is_raw`.
- **Audio/video**: extend the external tool invocation or tag reader.
- Add fixtures and an assertion to the e2e suite.

### Adding a keeper rule

1. Add a variant to `Rule` in `rules.rs`.
2. Add its `label()`.
3. Add a `score()` arm.
4. Add it to the Preferences dropdown if it should be user-selectable.
5. Add a test for the ordering/tie-break behavior.

Rules are comparable and serialized with `#[serde(tag = "rule", content = "value")]`, so new
variants must remain deserializable from old settings.

### Adding an action

1. Add a variant to `Action` in `plan.rs`, plus `verb()` and `key()`.
2. Enforce it in `build_plan` (identity requirements, same-device requirements, warnings).
3. Implement it in `exec::execute`, journalling before and after.
4. Implement its reverse in `exec::undo`, or document that it is irreversible.
5. Add a `safety.rs` invariant test; every new action needs one.
6. Expose it in the CLI and, if appropriate, the GUI dropdown.

### Adding a detector

1. Add a `Modes` flag in `model.rs`.
2. Implement a print type with `to_bytes`/`from_bytes`, a `fingerprint`, and a `cluster` function.
3. Hook it into `engine::scan_inner`, including representative selection, cache kind and stage.
4. Add thresholds to `Thresholds` with sensible defaults.
5. Report missing external tools as notes, never as silent empty results.
6. Add fixtures and accuracy coverage.

### Rules for contributions

From `CONTRIBUTING.md`:

- File-changing logic belongs in `deduper-core`, behind `build_plan` and `execute`.
- Preserve the invariants; add a test in `tests/safety.rs` for any new action or rule.
- No network access and no telemetry. External tools run as separate programs found on `PATH`
  (`similar/tools.rs`).
- Bump `cache.rs::DOC_VERSION` or `PHOTO_VERSION` when document or photo fingerprints change
  meaning, `ALGO_VERSION` for anything else (that one re-analyzes every kind).
- Run `make lint` and `make test`, plus `make e2e` when touching the app or CLI.
- License is MIT OR Apache-2.0.

---

## 20. Troubleshooting and limitations

### Common issues

- **"Changed since the scan"** — the file's size, mtime or inode changed, or its keeper vanished.
  Deduper skips it rather than acting on stale facts. Scan again.
- **Missing similar matches** — install the relevant helper: `fpcalc` for music, FFmpeg for
  videos, `pdftotext` for PDFs, libheif for HEIC/AVIF. A note after the scan names the missing
  tool.
- **Space did not come back** — moved files still occupy space in `dupes-found`; Trash still
  occupies space until emptied. Extra hardlinks or filesystem snapshots also keep blocks alive.
  `empty-old` only deletes while the keeper is intact (and byte-identical for exact moves).
- **Cloud drive missing** — check `rclone listremotes`; connect with `deduper cloud connect`,
  or `rclone config` for MEGA. Ubuntu's rclone lacks the MEGA backend.
- **Undo says a file already exists** — Deduper never overwrites. Move the new file aside and undo
  again, or restore by hand from the manifest.
- **Scans feel slow** — the first scan reads every plausible candidate; later scans use the cache.
  HDDs are intentionally read gently. Pause or cancel as needed.
- **`cache stats` path** — the live cache is `fingerprints.db`; an older man page may mention
  `cache.db`.

### Known limitations

- Linux only: the code uses Unix APIs (`libc`, `statfs`, FIEMAP, FICLONE) and GTK/libadwaita.
- Cloud scans find exact copies only; similar detection needs local files.
- No archive inspection (zip/tar contents), no clip-inside-video matching, no `io_uring`, no live
  watch mode.
- No translations yet beyond the gettext scaffolding, and only part of the interface is wrapped.
- No AppImage and no Flathub publication in the repository.
- System folders are refused by design.
- The CSV import rebuilds groups from the sheet; it is not a general-purpose merge tool.

---

## 21. Glossary

| Term | Meaning |
| --- | --- |
| **Exact group** | Files with byte-identical content. |
| **Similar group** | Files that a detector considers the same content despite different bytes. |
| **Exact set** | Inside a similar group, the subset of members that are byte-identical. |
| **Keeper** | The file a group keeps. Protected files always win. |
| **Protected / reference root** | A folder compared against but never modified. |
| **Selection** | The marked files plus each group's keeper. |
| **Plan** | A validated list of operations for one action. |
| **Batch** | One executed plan, identified by an id and a timestamped folder. |
| **Journal** | SQLite database recording every operation before and after it happens. |
| **dupes-found** | Default move destination; one per drive when needed. |
| **Partial hash** | xxHash3 of head/middle/tail, used to avoid full reads. |
| **Full hash** | BLAKE3 of the whole file. |
| **pHash / dHash** | 64-bit perceptual image hashes. |
| **MinHash / LSH** | Approximate Jaccard similarity for document text. |
| **Fingerprint cache** | SQLite cache of hashes/media facts keyed by file identity. |
| **Saved review** | Scan result + selection + keepers + exclusions, re-checked on open. |
| **Staging folder** | `pending-delete/`, where GUI permanent deletes wait 15 seconds. |
