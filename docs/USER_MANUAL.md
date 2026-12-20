# Deduper — Simple User Manual

This is the short, plain-language guide. The app also has a built-in manual with more detail
(**User Manual** in the ☰ menu, or **F1**). For how the internals work, see
[`DOCUMENTATION.md`](DOCUMENTATION.md).

Deduper finds copies of your files and helps you keep one of each. It works offline, it only
reads while scanning, and it does not change anything until you confirm.

---

## 1. The three promises

- **Scanning changes nothing.** It only reads your files.
- **One copy always survives.** Deduper refuses any clean-up that would remove the last copy of
  something, and it never touches folders you mark **Protected**.
- **Mistakes can be undone.** Moves to `dupes-found`, moves to the Trash, hardlink replacements and
  copy-on-write clones can all be undone from History. Permanent deletes give you 15 seconds to
  change your mind in the app.

---

## 2. Install and start

**From a Debian/Ubuntu package:**

```sh
sudo apt install ./deduper_0.3.0_amd64.deb
```

Use `apt install`, not `dpkg -i`, so the helper tools are installed too.

**From source:**

```sh
sudo apt install build-essential libgtk-4-dev libadwaita-1-dev \
  libchromaprint-tools ffmpeg poppler-utils libheif-examples
make
make install
```

Then start the desktop app with **Deduper** from your applications menu, or run:

```sh
deduper-gtk
```

There is also a command-line version called `deduper` (see §12).

---

## 3. Your first clean-up in five steps

1. **Pick a scan type** in the left sidebar. Start with **Identical files** — it is the fastest and
   safest.
2. **Add folders** with **Add Folder…**. Everything inside, including subfolders, is scanned.
3. **Mark your main library Protected** with the switch next to it, if you have one. Protected
   files are compared against but never changed. For example: scan `Downloads`, protect
   `Pictures/Library`.
4. Press **Start Scan** and wait. You can pause, resume or cancel at any time.
5. On the results page, check what is selected, then press **Fix Duplicates** and confirm.

That is the whole loop. The next sections explain the choices.

---

## 4. Choosing what to scan

### Scan types

| Scan type | What it finds |
| --- | --- |
| **Identical files** | Files with exactly the same contents, whatever their names. Fastest. |
| **Photos** | Identical photos plus resized, re-saved, converted, mirrored or rotated copies. |
| **Music** | The same song in another format or bitrate. |
| **Videos** | Identical videos plus re-encoded or resized copies. |
| **Documents & ebooks** | The same text as PDF, DOCX, ODT, TXT, EPUB, MOBI, CBZ and more. |
| **Deep scan** | Every detector in one pass. Slowest, most thorough. |

Every scan type also finds byte-for-byte identical copies.

**Similar** matches (photos, music, videos, documents) are shown for you to review and are never
selected automatically. Only identical copies are pre-selected.

### Options

- **Ignore files smaller than** — skips tiny files (1 KB by default).
- **Ignore files larger than** — skips huge files if you want.
- **Similarity** — *Strict* finds fewer false matches, *Loose* finds more but needs care.
- **Include hidden files and folders** — also scans names starting with a dot.
- **Skip folders and patterns** — leave out folders or patterns such as `*.tmp` or `Steam`.
  Version-control folders, caches, the Trash, `node_modules` and `dupes-found` are always skipped.

### Profiles

**Profiles** saves your current folders and options under a name, such as “Photo library” or
“Downloads check”. Load one whenever you need that setup again.

---

## 5. Reading the results

Files are shown in **groups**. Each group header tells you:

- how many files are in the group;
- whether they are **Identical** or **Similar** (with a score);
- how much space is extra.

Inside a group:

- **KEEP** marks the copy that stays.
- **PROTECTED** marks a file in a protected folder. It always stays.
- The checkbox selects a file to clean up.
- **All types** filters by file type, and **Filter by path** searches paths.

Helpful controls:

- **J** and **K** (or **N** and **P**) jump to the next and previous group.
- **Space** ticks or unticks the highlighted file.
- **Left** and **Right** fold or unfold the highlighted group.
- **Collapse All Groups** in the toolbar folds everything.
- The **thumbnail view** shows photos and videos as pictures — often the quickest way to judge
  similar photos.
- Click a file to preview it. **Open** opens it in its usual app, **Show in Folder** opens your
  file manager, and **Keep This One** makes it the keeper.
- **Compare Side by Side** (**Ctrl+E**) shows every file in the group next to each other.

---

## 6. Choosing which copy to keep

Deduper picks a keeper for you using **keeper rules**. The recommended order:

1. Avoid Downloads, caches and temporary folders.
2. Prefer the highest quality (resolution, lossless, bitrate, sharpness).
3. Prefer the copy with the most metadata.
4. Prefer the oldest copy.
5. Prefer the shortest path.
6. Prefer a name without “copy” markers.

You can change the rules in **Preferences → Keeper Rules**, or use the **Auto Select** menu on the
results page for a quick choice: keep the oldest, newest, largest, shortest path, or files in a
folder you pick.

**Protected files always win**, regardless of the rules.

### Choosing by hand

Tick or untick any file. Deduper always keeps at least one copy in each group: if you tick the
last unselected file, it refuses and explains why. Ticking the keeper hands the keeper role to the
best remaining copy.

### Excluding a group

Right-click a group (or long-press, or press the **Menu** key) and choose **Exclude Group from
Selection**. Its files are unselected and stay out of Auto Select and Fix until you choose
**Include Group in Selection** again. Use this for groups you want to deal with later.

---

## 7. Fixing duplicates

Pick an action in the bottom bar, then press **Fix Duplicates** (or **Delete**).

| Action | What it does | Can it be undone? |
| --- | --- | --- |
| **Move to dupes-found folder** *(recommended)* | Moves extras to a dated folder, keeping their original layout and a `MANIFEST.jsonl`. Files stay on their own drive. | Yes, from History. |
| **Move to Trash** | Uses your desktop Trash. | Yes, from History or the Trash. |
| **Delete permanently** | Byte-checks each file against the keeper, then deletes it. | 15 seconds in the app; after that, no. |
| **Replace with hardlinks** | Each path becomes another name for the kept file, freeing space. Editing one changes all. | Yes. |
| **Replace with copy-on-write clones** | On btrfs, XFS and bcachefs, copies share disk blocks but stay independent files. | Yes. |

Before anything happens, a confirmation shows:

- what will be done and the first few files;
- free space on each affected drive;
- warnings, such as files with other hardlinks or on a snapshotting filesystem.

For a permanent delete of more than 100 files or 10 GB, you must type `DELETE`.

While files are being handled, a **Stop** button appears in the bottom bar. Deduper finishes the
file in hand, then stops: files already handled stay handled and can be undone from History, and
the rest are left as they were. (A file stuck on an unresponsive network drive is finished, or
times out, before the stop takes effect.)

Every file is checked again just before it is touched. Anything that changed since the scan is
skipped, never forced.

> **Similar files** can only be moved or trashed. Deduper never permanently deletes a file that is
> merely similar to its keeper, and never replaces it with a link.

---

## 8. Undo, History and emptying old duplicates

- Right after a clean-up, the message at the bottom has an **Undo** button.
- **History** (sidebar, or **Ctrl+H**) lists every clean-up. **Undo** puts the files back.
- Moved files sit in `dupes-found`. After 30 days, Deduper offers to empty them at startup:
  **Empty** deletes them for good, **Remind Me Later** waits a week.
- Emptying is careful: a copy is deleted only while the file that was kept still exists and, for
  identical moves, is still byte-identical. Otherwise the copy stays.
- Even without Deduper's history, you can restore a batch from its manifest:

  ```sh
  deduper restore ~/dupes-found/2026-11-26_101500 --execute
  ```

Space from moved files and Trash comes back only when you empty those folders.

---

## 9. Saving, exporting and importing

### Save for later

Not finished reviewing? Press the **bookmark** button in the results toolbar (or **Ctrl+S**).
Deduper saves the results together with your selection, keepers and excluded groups. Reopening it
checks every file against the disk: gone files leave their groups, changed files are unselected,
and a group whose keeper changed is excluded, so nothing acts on stale information.

Saved reviews appear at the top of **History**. **Open Saved Results…** (**Ctrl+O**) opens one
from any folder, including a JSON report or a CSV.

### Export

The export button (next to the bookmark) saves:

- **CSV** — one row per file, for spreadsheets. It includes the selection, keeper and excluded
  groups, so it can be imported again.
- **HTML report** — one page to read or share in any browser.
- **JSON** — the complete scan, usable with `deduper apply`.

### Import from CSV

**Import from CSV…** opens a CSV exported by Deduper, including one edited in a spreadsheet
(comma, semicolon or tab separated).

- Change the **selected** column to `true`/`false` to choose files.
- Change **keeper** to choose the copy that stays.
- Change **excluded** to leave a group out.
- Only **group**, **path** and **size** are required, so you can build a sheet by hand. Rows with
  the same group number belong together.

The safety rules still apply: a keeper is never selected, every group keeps a copy, protected
files stay unselected, and files that changed since the export are left alone.

---

## 10. Photos, music, videos and documents

### Photos

Deduper finds resized, re-compressed, converted, mirrored and rotated copies, including HEIC/AVIF
and camera RAW previews. A RAW file and the JPEG saved beside it count as one shot and are never split by Auto
Select.

The thumbnail view is the best way to review similar photos. **Compare Side by Side** highlights
the best size and resolution.

### Music

Matching uses acoustic fingerprints (Chromaprint) plus tags and MusicBrainz ids. Install
`libchromaprint-tools` for fingerprinting. Without it, Deduper falls back to tags and duration.

### Videos

Matching compares ten frames and the duration. It needs **FFmpeg**. Video previews use an FFmpeg
still, so GStreamer is not required.

### Documents and ebooks

Deduper compares extracted text in PDF, DOCX, ODT, TXT, EPUB, MOBI/AZW3 and CBZ comics. PDFs need
`pdftotext` (poppler). Ebooks sharing an ISBN match too.

If a helper is missing, a note after the scan says which one.

---

## 11. Cloud drives

Deduper can find exact duplicates on Google Drive, OneDrive, Dropbox, Box, pCloud, MEGA and other
services that [rclone](https://rclone.org) supports — without downloading your files.

1. Install rclone if needed: `sudo apt install rclone`.
2. Click **Add Cloud Drive…**.
3. Under **Connect a drive**, choose the provider and a name, then **Connect**. Your browser opens
   the provider's sign-in page. Deduper never sees your password; rclone keeps the access on your
   computer.
4. Under **Your drives**, optionally type a folder, then **Add**.
5. Scan. Files are compared by the checksums the provider already stores.

Things to know:

- Cloud scans find **exact copies only**. Similar photos and music need local files.
- Cloud drives and folders on this computer are scanned separately. If your list has both,
  Deduper asks which kind to scan.
- Duplicates are moved **on the drive** into `dupes-found/<date>/` inside the scanned folder.
- You can undo the move from History.
- Google Docs, Sheets and Slides are skipped because they have no checksum.
- MEGA signs in with email/password, so set it up with `rclone config` in a terminal. Ubuntu's
  rclone leaves MEGA out; install rclone from rclone.org for it.

Folder-synced copies of cloud drives (Google Drive for desktop, OneDrive, Dropbox, Nextcloud) and
FUSE mounts can be scanned as ordinary folders with every detector. Online-only placeholders are
skipped, never downloaded.

---

## 12. Tidy up

**Tidy up** in the sidebar finds:

- empty folders,
- empty files,
- broken links.

Choose the folders, press **Find**, untick anything you want to keep, then **Move to Trash**. It
is one undoable batch.

The command-line equivalent is `deduper tidy ~/Downloads --execute` (dry run without
`--execute`).

---

## 13. Preferences and the weekly check

Open **Preferences** from the ☰ menu or with **Ctrl+,**.

- **Keeper Rules** — decide which copy stays. Reorder rules, add rules, prefer or avoid a folder,
  or reset to the recommendation.
- **Weekly check** — scans your saved folders once a week in the background, read-only, and
  notifies you when new duplicates take up more than 50 MB. Needs systemd.
- **Fingerprint cache** — shows its size and lets you clear it. Clearing is safe; the next scan
  just reads files again.
- **Window** — **F9** hides or shows the sidebar, and Deduper remembers your choice in wide
  windows.

---

## 14. Command line quick start

The `deduper` command does everything the app does. **It is a dry run unless you add `--execute`.**

```sh
# Find duplicates (never changes files)
deduper scan ~/Downloads

# Protect your library, scan something else against it
deduper scan ~/Downloads --ref ~/Pictures/Library

# Find similar photos and music too
deduper scan ~/Pictures --mode photos,music

# Select and move extras (first without --execute)
deduper scan ~/Music --mode music --action move --similar
deduper scan ~/Music --mode music --action move --similar --execute

# Save a report, then act on it
deduper scan ~/Docs --json report.json
deduper apply report.json --action trash --execute

# CSV through a spreadsheet
deduper scan ~/Photos --format csv > dupes.csv
# edit keeper/selected/excluded, then:
deduper apply dupes.csv --action trash --execute

# History and undo
deduper history
deduper undo

# Tidy and restore
deduper tidy ~/Downloads --execute
deduper restore ~/dupes-found/2026-11-26_101500 --execute

# Cloud
deduper cloud list
deduper cloud connect gdrive drive
deduper scan gdrive:Photos --ref gdrive:Library --action move --execute
```

Defaults can be saved in `~/.config/deduper/config.toml`:

```toml
mode = "exact,photos"
min_size = 4096
exclude = ["Steam", "*.tmp"]
ref = ["~/Pictures/Library"]
action = "move"
to = "~/dupes-found"
keep = "oldest"
```

`deduper --help` and `man deduper` list every option. Exit codes: `0` no duplicates, `1`
duplicates found, `2` error, `3` partial (some files skipped).

---

## 15. Keyboard shortcuts

| Keys | Action |
| --- | --- |
| **Ctrl+N** | New scan |
| **Ctrl+Enter** | Start scan |
| **Ctrl+H** | History |
| **Space** | Select/unselect the highlighted file |
| **J / K** (or **N / P**) | Next / previous group |
| **Left / Right** | Fold / unfold the highlighted group |
| **Menu** or **Shift+F10** | Group menu (exclude, compare) |
| **Ctrl+E** | Compare side by side |
| **Ctrl+F** | Filter by path |
| **Ctrl+A** | Auto select |
| **Ctrl+Shift+A** | Select none |
| **Delete** | Fix duplicates |
| **Ctrl+S** | Save results for later |
| **Ctrl+O** | Open saved results |
| **F9** | Show/hide sidebar |
| **F1** | User Manual |
| **Ctrl+,** | Preferences |
| **Ctrl+?** | All shortcuts |
| **Ctrl+Q** | Quit |

---

## 16. Troubleshooting

**“Changed since the scan” or “skipped.”**  
A file was edited, moved or deleted after the scan, so Deduper left it alone. Scan again to see the
current state.

**Music, video or PDF matches are missing.**  
Install the helper tools: `fpcalc` (Chromaprint), FFmpeg, `poppler-utils`, and libheif for
HEIC/AVIF. The Debian package installs them for you. A note after the scan names any missing tool.

**The scan is slow.**  
The first scan reads every plausible match; later scans reuse the fingerprint cache. Hard disks
are read gently on purpose. Pause the scan if you need the computer.

**Space did not come back.**  
Files in `dupes-found` or the Trash still use space until you empty them. Files with other
hardlinks, or on filesystems with snapshots, free space only when every link or snapshot is gone.

**A cloud drive is missing in Add Cloud Drive.**  
Check that rclone is installed and the drive shows in `rclone listremotes`. For MEGA, use rclone
from rclone.org, since some distributions leave MEGA out.

**Undo says a file already exists.**  
Something new now sits at the original path. Deduper never overwrites it. Move it aside and undo
again, or restore by hand from the `dupes-found` folder and its `MANIFEST.jsonl`.

**I want to be extra careful.**  
Mark your main folders **Protected**, use **Strict** similarity, leave similar groups unselected,
and start with **Move to dupes-found** rather than permanent delete. Keep `dupes-found` for a
while before emptying it.

---

## 17. Privacy and where things are stored

Deduper works entirely offline. It never sends your files, their names, fingerprints or anything
else anywhere. It has no telemetry and no update checks.

The one exception is a cloud drive you add yourself: then rclone lists that drive's files from
your provider and moves duplicates within it when you confirm.

Everything Deduper stores stays in your home folder:

| What | Where |
| --- | --- |
| Settings | `~/.config/deduper/settings.json` |
| Command-line defaults | `~/.config/deduper/config.toml` |
| History (action journal) | `~/.local/share/deduper/journal.db` |
| Saved reviews | `~/.local/share/deduper/saved/` |
| Fingerprint cache | `~/.cache/deduper/` |
| Default moved duplicates | `~/dupes-found/` |

---

## 18. A safe routine

1. Scan with **Identical files** first.
2. Protect your main library.
3. Review the pre-selected copies, especially similar groups.
4. Use **Move to dupes-found**, not permanent delete.
5. Check History and undo anything unexpected.
6. Let `dupes-found` sit for a few weeks, then empty it.
