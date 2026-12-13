# Getting started

Deduper finds copies of your files (documents, ebooks, photos, videos, music and anything else) and helps you keep exactly one of each. It works on your own computer, offline, and on cloud drives you connect yourself.

Deduper is built to be safe:

- **Scanning only reads.** Nothing is changed until you review the results and confirm.
- **Every group keeps a copy.** Deduper refuses any clean-up that would remove the last copy of something.
- **Protected folders are never touched.** Mark your main library as Protected and it is only compared against.
- **Everything can be undone.** Duplicates go to a dupes-found folder or the Trash, and every clean-up is listed in History with an Undo button. Permanent deletes get a 15-second Undo.

## Your first scan in three steps

1. **Choose what to scan.** Pick a scan type in the sidebar (Identical files is the fastest and safest start), then add the folders where duplicates might be with **Add Folder…**.
2. **Start Scan.** A progress page shows what Deduper is doing. You can pause, resume or cancel at any time.
3. **Review and fix.** Deduper shows the duplicates in groups and selects the extra copies for you. Check them, then press **Fix Duplicates**.

Tip: the **Welcome Tour** in the main menu (☰) shows these steps again.

# Choosing what to scan

The first page (Step 1) holds everything a scan needs.

## Folders

- **Add Folder…** adds one or more folders. Everything inside them is scanned, including subfolders.
- **Add Cloud Drive…** adds a Google Drive, OneDrive, Dropbox, Box, pCloud or MEGA folder (see Cloud drives).
- **Protected** (the switch on each folder): files in a protected folder are compared against but never moved, deleted or replaced. Use it for your main photo library or music collection, and scan a messy Downloads folder against it.
- The trash button removes a folder from the list. It does not touch any files.
- **Profiles** saves the current folders and options under a name, and loads them again later. Handy for "Photos clean-up" and "Downloads check" setups.

You can also start Deduper from your file manager: right-click a folder and choose **Find Duplicates** (Files with python3-nautilus, Dolphin and Nemo), or run `deduper-gtk FOLDER…`.

## Options

- **Ignore files smaller than** skips tiny files (1 KB by default), which are rarely worth the time.
- **Ignore files larger than** skips very large files, for example disk images.
- **Similarity** sets how alike photos, songs, videos and documents must be to count as similar: Strict finds the fewest false matches, Loose finds more but needs careful review.
- **Include hidden files and folders** also scans names that start with a dot.
- **Skip folders and patterns** leaves out folders or name patterns such as `*.tmp` or `Steam`. Version-control folders, caches, the Trash, `node_modules` and dupes-found folders are always skipped.

# Scan types

Pick one in the sidebar. Each also finds byte-for-byte identical copies.

- **Identical files**: files whose contents are exactly the same, whatever their names or dates. Files with a unique size are never even opened, and possible matches are confirmed with a full BLAKE3 hash. This is the fastest scan.
- **Photos**: also finds resized, re-compressed, converted, mirrored and rotated copies of the same picture (JPEG, PNG, WebP, TIFF, HEIC, AVIF and camera RAW previews). A RAW file and the JPEG saved beside it count as one shot.
- **Music**: also finds the same recording in another format or bitrate, using acoustic fingerprints (Chromaprint's `fpcalc`), tags and MusicBrainz ids.
- **Videos**: also finds re-encoded or resized copies by comparing ten frames and the duration. Needs FFmpeg.
- **Documents & ebooks**: also finds the same text in another format or edition: PDF, DOCX, ODT, TXT, EPUB, MOBI/AZW3 and CBZ comics. Ebooks with the same ISBN match too. Needs `pdftotext` for PDFs.
- **Deep scan**: runs every detector over every file. The slowest and most thorough.

Similar matches are never selected automatically: they wait for your review. Deduper uses a fingerprint cache, so a second scan of the same folders is much faster.

Spinning hard disks and network shares are read gently, in on-disk order. Online-only files from Nextcloud, iCloud and similar sync apps are skipped rather than downloaded.

# Reviewing results

Step 3 shows how much space can be freed and every group of duplicates.

## The list

- Each **group** starts with a header: the number of files, the type, how much is extra, and whether the copies are **Identical** or **Similar** (with a score).
- **KEEP** marks the copy that stays. **PROTECTED** marks files in protected folders, which are always kept.
- The checkbox selects a file for the clean-up. Space toggles the highlighted file.
- **All types** filters by type, and **Filter by path** shows only groups with a matching path.
- **J** and **K** (or N and P) jump to the next and previous group.
- **Fold a group** with the arrow at the start of its header, or press **Left** on any of its rows (**Right** unfolds it). A folded group shows only its header, with how many of its files are selected. The **Collapse All Groups** button in the toolbar folds or unfolds every group. Folded groups keep their selection and are still fixed with the rest; they are also left out of the thumbnail view until you unfold them.
- The **thumbnail view** button shows photos and videos as a grid of pictures, which is often the quickest way to judge similar photos.

## Preview and comparing

Click a file to see it on the right with its size, date, dimensions, duration and other details. **Open** opens it in its usual app, **Show in Folder** opens your file manager there, and **Keep This One** makes it the copy that stays.

**Compare Side by Side** (Ctrl+E) shows every file in the group next to each other. The best size and resolution are highlighted, and any card can be made the keeper.

## Duplicate folders

When whole folders are copies of each other, a banner says so. **Review Folders** lists them: choose the folder to keep in each group, and the copies in the others are selected for you.

# Selecting files

## Auto Select

Deduper selects the extra copies in identical groups as soon as a scan ends. The **Auto Select** menu changes how the copy to keep is chosen:

- **Recommended** uses your keeper rules (see Preferences).
- Quick rules such as keeping the oldest, newest, largest or shortest-path copy.
- **Keep files in a folder…** prefers copies inside a folder you pick.
- **Also select in similar groups** selects the extra copies in similar groups too. Check them in the preview first: similar files are not identical.

**Select None** clears the whole selection.

## Choosing by hand

Tick or untick any file. Deduper always keeps at least one copy in each group: if you tick the last unticked file, it refuses and tells you why. Ticking the keeper hands the keeper role to the best remaining copy.

## Excluding a group

Right-click a group (or long-press it, or press the Menu key) and choose **Exclude Group from Selection**. Its files are unselected, and the group stays out of Auto Select, the folder tools and Fix until you choose **Include Group in Selection** from the same menu. Excluded groups say "excluded from selection" in their header, and the exclusion is kept when you save results for later.

# Fixing duplicates

Choose what happens to the selected files in the bottom bar, then press **Fix Duplicates** (or the Delete key).

- **Move to dupes-found folder** (recommended): files move to a dated folder inside dupes-found, keeping their original folder layout, with a MANIFEST.jsonl that records where each came from. Files stay on their own drive, so nothing is copied between drives. Click the folder button to choose where dupes-found is.
- **Move to Trash**: the desktop Trash, where you can also restore them.
- **Delete permanently**: each file is byte-checked against the copy that stays, then deleted. You get 15 seconds to undo. Deleting more than 100 files or 10 GB asks you to type DELETE.
- **Replace with hardlinks**: each copy becomes another name for the kept file, freeing the space while every path keeps working. Editing one changes all of them.
- **Replace with copy-on-write clones**: on btrfs, XFS and bcachefs, each copy shares the kept file's disk blocks but stays a separate file you can edit.

Before anything happens, a confirmation shows what will be done, the free space on each drive and any warnings (for example, files with other hardlinks, or snapshots that keep the space in use). Every file is checked again just before it is touched: anything that changed since the scan is skipped. Similar files can only be moved or trashed, never deleted or replaced by links.

While Deduper checks the selection and while it works, a spinner turns in the bottom bar and the window stays usable; with many files, or files on a slow or network drive, this can take a while. Large files moved to another drive are copied and verified one by one, so the count advances file by file.

# Undo and History

- Right after a clean-up, the message at the bottom has an **Undo** button.
- **History** (sidebar, or Ctrl+H) lists every clean-up with its date, size and state. **Undo** puts the files back where they were. The folder button opens the dupes-found folder.
- Files that sit in dupes-found for 30 days trigger a reminder at start-up: **Empty** deletes them for good (only while the copy that was kept is still there), or **Remind Me Later**.
- Even without Deduper's history, `deduper restore BATCH_FOLDER` puts files back using the batch's MANIFEST.jsonl.

# Saving, exporting and importing

## Save for later

Not finished reviewing? Press the bookmark button in the results toolbar (or Ctrl+S). Deduper saves the results together with your selection, the copies to keep and the excluded groups. Saving again updates the same saved review.

Saved reviews are listed at the top of **History** under **Saved for later**: **Open** brings one back, and the trash button forgets it (your files are not touched). **Open Saved Results…** in the main menu (Ctrl+O) opens a saved review, a CSV or a JSON report from any folder.

When a saved review opens, every file is checked against the disk. Files that are gone leave their group, files that changed are unselected, and a group whose kept copy changed is excluded, so nothing is acted on from out-of-date facts. A message tells you what changed.

## Export

The export button (next to the bookmark) saves the results as:

- **CSV**, one row per file, for spreadsheets. It includes the selection, the keeper and excluded groups, so it can be imported again.
- **HTML report**, a single page to read or share in any browser.
- **JSON**, the complete scan, which `deduper apply` can act on.

## Import from CSV

**Import from CSV…** (in the export menu) opens a CSV exported by Deduper, including one you have edited in a spreadsheet. Spreadsheets that save with semicolons or tabs work too.

- Change the **selected** column to true or false to choose which files are cleaned up, **keeper** to choose the copy that stays, and **excluded** to leave a group out.
- Only the **group**, **path** and **size** columns are required, so you can also build a list by hand: rows with the same group number are one group.
- The usual rules still apply on import: a keeper is never selected, every group keeps a copy, protected files stay unselected, and files that changed since the export are left alone. Delete and link actions still byte-check each file against its keeper.

# Cloud drives

Deduper finds exact duplicates on Google Drive, OneDrive, Dropbox, Box, pCloud, MEGA and the many other services rclone supports, without downloading your files.

1. Install rclone if it is missing (`sudo apt install rclone`).
2. Click **Add Cloud Drive…** on the first step. Under **Connect a drive**, choose the provider and a name, then **Connect**: your browser opens the provider's sign-in page. Deduper never sees your password; rclone keeps the access on this computer. (MEGA signs in with email and password: set it up with `rclone config` in a terminal, and note that Ubuntu's rclone leaves MEGA out, so install rclone from rclone.org for it.)
3. Under **Your drives**, optionally type a folder on the drive, then **Add**.
4. Start the scan. Files are compared by the checksums the provider already stores.

Duplicates are moved on the server into a dupes-found folder inside the scanned folder, keeping their layout. Each file and its keeper are checked again just before the move, and the move can be undone from History. Cloud scans find exact copies only, are scanned separately from folders on this computer (Deduper asks which to scan when the list has both), and skip Google Docs, Sheets and Slides, which have no checksum.

# Tidy up

**Tidy up** in the sidebar finds empty folders, empty files and broken links in the folders you chose on the first step. Pick the kinds to look for, press **Find**, untick anything you want to keep, then **Move to Trash**. It is one undoable batch, from the message or from History.

# Preferences

Open Preferences from the main menu or with Ctrl+comma.

## Keeper rules

The rules decide which copy stays when Deduper selects for you. They are tried from the top; the first rule that tells the copies apart decides, and protected files are always kept. The recommended order avoids Downloads, caches and temporary folders, then prefers the highest quality, the richest metadata, the oldest copy, the shortest path and a name without "copy" markers. Add rules (including **Prefer a Folder…** and **Avoid a Folder…**), move them up and down, remove them, or go back to the recommended rules.

## General

- **Weekly check**: scans your saved folders once a week in the background, read-only, and notifies you when new duplicates take up more than 50 MB. Needs systemd.
- **Fingerprint cache**: shows its size and clears it. Clearing is safe; the next scan just reads files again.

## Window

- The button at the left of the header bar (or F9) hides and shows the sidebar. Deduper remembers your choice.
- In a narrow window the sidebar slides over the page, and the preview moves out of the way.

# Command line

The `deduper` command does everything the app does, for scripts and servers. It is a dry run unless you add `--execute`.

- `deduper scan ~/Pictures --ref ~/Pictures/Library` finds duplicates; `--mode photos,music` adds detectors.
- `deduper scan ~/Downloads --action move --execute` selects and moves the extra copies to ~/dupes-found.
- `deduper scan ~/Pictures --format csv > review.csv`, edit it, then `deduper apply review.csv --action trash --execute`.
- `deduper apply FILE --action …` acts on a JSON report, a saved review or a CSV.
- `deduper saved` lists reviews saved in the app; `deduper history` lists clean-ups; `deduper undo` undoes the last one.
- `deduper tidy FOLDER`, `deduper empty-old`, `deduper restore BATCH_FOLDER`, `deduper cache stats`, `deduper cloud list`.

`deduper --help` and `man deduper` list every option. Defaults can be set in ~/.config/deduper/config.toml.

# Keyboard shortcuts

- **Ctrl+N** new scan, **Ctrl+Enter** start the scan, **Ctrl+H** History
- **Space** select or unselect the highlighted file, **J / K** next or previous group
- **Left / Right** fold or unfold the highlighted group
- **Menu key** or **Shift+F10** the group menu (exclude, compare)
- **Ctrl+E** compare the group side by side, **Ctrl+F** filter by path
- **Ctrl+A** auto select, **Ctrl+Shift+A** select none, **Delete** fix duplicates
- **Ctrl+S** save results for later, **Ctrl+O** open saved results
- **F9** show or hide the sidebar, **F1** this manual
- **Ctrl+comma** Preferences, **Ctrl+?** all shortcuts, **Ctrl+Q** quit

# Privacy

Deduper works offline. It never sends your files, their names, fingerprints or anything else anywhere, and has no telemetry or update checks. The only exception is a cloud drive you add yourself: then rclone lists that drive's files from your provider and moves duplicates within it when you confirm.

Everything Deduper stores stays in your home folder:

- Settings: ~/.config/deduper/settings.json
- History (the action journal): ~/.local/share/deduper/journal.db
- Saved reviews: ~/.local/share/deduper/saved/
- Fingerprint cache: ~/.cache/deduper/

# Troubleshooting

- **"Changed since the scan" or "skipped"**: a file was edited, moved or deleted after the scan, so Deduper left it alone. Scan again to see the current state.
- **Music, video or PDF matches are missing**: install the helper tools (fpcalc from Chromaprint, FFmpeg, poppler-utils). The Debian package installs them for you. A message after the scan says which tool was missing.
- **The scan is slow**: the first scan reads every possible match; later scans reuse the fingerprint cache. Hard disks are read gently on purpose. Pause the scan if you need the computer for something else.
- **Space did not come back**: files in dupes-found or the Trash still use space until you empty them. Files with other hardlinks, or on file systems with snapshots, free space only when every link or snapshot is gone.
- **A cloud drive is missing in Add Cloud Drive**: check that rclone is installed and the drive shows in `rclone listremotes`.
- **Undo says a file already exists**: something new now sits at the original path. Deduper never overwrites it; move it aside and undo again, or restore by hand from the dupes-found folder.
