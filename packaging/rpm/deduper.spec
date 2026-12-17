# Binary RPM from a release build staged by scripts/stage.sh (see scripts/build-rpm.sh).
Name:           deduper
Version:        %{deduper_version}
Release:        1%{?dist}
Summary:        Careful duplicate file finder for documents, photos, music and video
License:        MIT OR Apache-2.0
URL:            https://deduper.invalid
BuildArch:      x86_64
AutoReqProv:    yes
Requires:       gtk4 >= 4.14, libadwaita >= 1.5
Requires:       chromaprint-tools, poppler-utils, libnotify
Recommends:     ffmpeg-free, libheif-tools, rclone
Suggests:       nautilus-python

%description
Deduper finds exact copies of any file plus look-alike photos, songs, videos,
documents and ebooks, then moves the extras to a dupes-found folder, the Trash,
or deletes them. Protected folders are never changed, every group keeps at least
one copy, and every move can be undone. Includes the desktop app (deduper-gtk)
and the command line tool (deduper). Works offline.

%install
cp -a %{stage}/. %{buildroot}/

%files -f %{filelist}
%license /usr/share/doc/deduper/copyright

%changelog
* Thu Dec 17 2026 Deduper contributors - 0.2.9-1
- Much faster scans of network shares and spinning disks (type by extension, small files read once); cached fingerprints in use are kept; Stop button for running clean-ups; less memory in Fix Duplicates and Undo; photo previews decoded in the background; smaller saved reports.

* Tue Dec 15 2026 Deduper contributors - 0.2.8-1
- Photo scans use far less memory and run faster (reduced-size JPEG and RAW decoding); leaner thumbnail grid; Import from CSV opens in the last export folder; security updates for zip and SQLite.

* Tue Dec 15 2026 Deduper contributors - 0.2.7-1
- Faster scans and matching from whole-program optimized release builds.

* Sun Dec 13 2026 Deduper contributors - 0.2.6-1
- Fix Duplicates 10-15x faster; mirrored and rotated photo copies; fewer wrong photo and document matches; long PDFs match their text and EPUB versions.

* Tue Dec 01 2026 Deduper contributors - 0.2.5-1
- Foldable groups; Fix Duplicates no longer freezes the window on large or slow selections.

* Fri Nov 27 2026 Deduper contributors - 0.2.4-1
- CSV export that keeps the selection, CSV import, and a built-in User Manual.

* Fri Nov 27 2026 Deduper contributors - 0.2.3-1
- Collapsible sidebar, exclude a group from selection, save results for later.

* Thu Nov 26 2026 Deduper contributors - 0.2.2-1
- Cloud drives through rclone (Google Drive, OneDrive, Dropbox, Box, pCloud, MEGA).

* Thu Nov 26 2026 Deduper contributors - 0.2.1-1
- See README for the 0.2.1 changes.
