use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Broad content category, decided by magic bytes first and extension second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Document,
    Ebook,
    Photo,
    Video,
    Music,
    Other,
}

impl Category {
    pub const ALL: [Category; 6] = [Category::Document, Category::Ebook, Category::Photo, Category::Video, Category::Music, Category::Other];

    pub fn label(self) -> &'static str {
        match self {
            Category::Document => "Documents",
            Category::Ebook => "Ebooks",
            Category::Photo => "Photos",
            Category::Video => "Videos",
            Category::Music => "Music",
            Category::Other => "Other files",
        }
    }
}

/// One folder the user asked to scan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Root {
    pub path: PathBuf,
    /// Reference (protected) roots are matched against but never modified.
    pub reference: bool,
}

/// Which detectors to run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Modes {
    pub exact: bool,
    pub photos: bool,
    pub music: bool,
    pub videos: bool,
    pub documents: bool,
    /// Look-alike file names ("report (1).pdf", "report final.pdf") as a review aid.
    #[serde(default)]
    pub names: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Modes { exact: true, photos: false, music: false, videos: false, documents: false, names: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    /// Max Hamming distance between 64-bit pHashes for photos.
    pub photo_phash: u32,
    /// Max Hamming distance between 64-bit dHashes for photos.
    pub photo_dhash: u32,
    /// Max Hamming distance between the 256-bit detail hashes of two photos that passed the
    /// pHash and dHash checks (tells apart photos that only share a layout).
    pub photo_detail: u32,
    /// Minimum acoustic similarity (0..1) for music.
    pub audio_similarity: f32,
    /// Max duration difference in seconds for music.
    pub audio_duration_s: f32,
    /// Max relative duration difference for videos.
    pub video_duration_ratio: f32,
    /// Frames (of 10) that must match for videos.
    pub video_frames: u32,
    /// Max Hamming distance per video frame.
    pub video_frame_distance: u32,
    /// Minimum Jaccard similarity for documents.
    pub doc_jaccard: f32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            photo_phash: 6,
            photo_dhash: 10,
            photo_detail: 50,
            audio_similarity: 0.85,
            audio_duration_s: 3.0,
            video_duration_ratio: 0.02,
            video_frames: 8,
            video_frame_distance: 8,
            doc_jaccard: 0.80,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanOptions {
    pub roots: Vec<Root>,
    /// Glob patterns matched against the full path and the file name.
    pub excludes: Vec<String>,
    pub min_size: u64,
    pub max_size: Option<u64>,
    /// Restrict to these categories. Empty = all.
    pub categories: Vec<Category>,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
    pub stay_on_filesystem: bool,
    pub modes: Modes,
    pub thresholds: Thresholds,
    /// Path to the fingerprint cache. None disables caching.
    pub cache_path: Option<PathBuf>,
    pub threads: Option<usize>,
    /// Run worker threads at idle CPU and I/O priority so the desktop stays responsive.
    pub low_priority: bool,
    /// Use half the cores (when `threads` is not set), so a scan leaves room for other work.
    #[serde(default)]
    pub gentle: bool,
    /// Hash candidates in physical on-disk order (set automatically for spinning disks).
    pub disk_order: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            roots: vec![],
            excludes: vec![
                "**/.git".into(),
                "**/node_modules".into(),
                "**/.cache".into(),
                "**/.local/share/Trash".into(),
                "**/.Trash-*".into(),
                "**/.Trash".into(),
                "**/.Trashes".into(),
                "**/$Recycle.Bin".into(),
                "**/Library/Caches".into(),
                "**/dupes-found".into(),
                "*.part".into(),
                "*.crdownload".into(),
            ],
            min_size: 1024,
            max_size: None,
            categories: vec![],
            include_hidden: false,
            follow_symlinks: false,
            stay_on_filesystem: true,
            modes: Modes::default(),
            thresholds: Thresholds::default(),
            cache_path: crate::paths::cache_db(),
            threads: None,
            low_priority: false,
            gentle: false,
            disk_order: false,
        }
    }
}

/// A regular file found by the walker. Never mutated after the scan. A scan holds one per file,
/// so it is kept small: no spare capacity in the path, 32-bit counts, nothing inline that only
/// some files have.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: crate::filepath::FilePath,
    pub size: u64,
    pub dev: u64,
    pub ino: u64,
    pub nlink: u32,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub mode: u32,
    pub category: Category,
    pub reference: bool,
    /// Index of the root this file was found under.
    pub root: u32,
    /// Media facts gathered by analyzers (for display and keeper rules). Left out of JSON when
    /// there are none, which is most files.
    #[serde(default, skip_serializing_if = "Media::is_empty")]
    pub media: Media,
    /// For files on a cloud drive: the provider's checksums as "type:hex" (md5, sha1, quickxor…).
    #[serde(default, skip_serializing_if = "<[String]>::is_empty")]
    pub remote_hashes: Box<[String]>,
}

impl FileEntry {
    /// What hardlinked paths share, for reading their content once: (dev, ino) when the file has
    /// other links, otherwise something only this file has (`index` is its place in the scan).
    /// Some FUSE and network mounts reuse inode numbers, so a lone file is never matched by its
    /// inode number alone.
    pub fn content_id(&self, index: usize) -> (u64, u64) {
        if self.nlink > 1 {
            (self.dev, self.ino)
        } else {
            (u64::MAX, index as u64)
        }
    }
}

/// In JSON, absent facts are left out. `metadata_fields` is always written: Deduper 0.2.7 and
/// older need it to read the file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate_kbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lossless: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<String>,
    /// Count of non-empty metadata fields (EXIF/ID3/OPF); richer wins ties.
    #[serde(default)]
    pub metadata_fields: u32,
    /// Photo sharpness (variance of the Laplacian on a 256 px copy); sharper wins among bursts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharpness: Option<f32>,
    /// MusicBrainz recording id from tags, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid: Option<String>,
}

/// A file's media facts, kept only when there are any. Most files have none, so this is one
/// pointer per file instead of a whole `MediaInfo` (about 150 bytes). Reads see the facts, or
/// none at all; the first write makes room for them.
#[derive(Debug, Clone, Default)]
pub struct Media(Option<Box<MediaInfo>>);

static NO_MEDIA: MediaInfo = MediaInfo {
    width: None,
    height: None,
    duration_s: None,
    bitrate_kbps: None,
    lossless: None,
    title: None,
    artist: None,
    taken: None,
    metadata_fields: 0,
    sharpness: None,
    mbid: None,
};

impl Media {
    pub fn is_empty(&self) -> bool {
        self.0.as_deref().is_none_or(MediaInfo::is_empty)
    }
}

impl std::ops::Deref for Media {
    type Target = MediaInfo;
    fn deref(&self) -> &MediaInfo {
        self.0.as_deref().unwrap_or(&NO_MEDIA)
    }
}

impl std::ops::DerefMut for Media {
    fn deref_mut(&mut self) -> &mut MediaInfo {
        self.0.get_or_insert_with(Default::default)
    }
}

impl From<MediaInfo> for Media {
    fn from(m: MediaInfo) -> Media {
        Media((!m.is_empty()).then(|| Box::new(m)))
    }
}

impl Serialize for Media {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Media {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Media, D::Error> {
        MediaInfo::deserialize(d).map(Media::from)
    }
}

impl MediaInfo {
    /// No facts at all (the case for most files).
    pub fn is_empty(&self) -> bool {
        self.width.is_none()
            && self.height.is_none()
            && self.duration_s.is_none()
            && self.bitrate_kbps.is_none()
            && self.lossless.is_none()
            && self.title.is_none()
            && self.artist.is_none()
            && self.taken.is_none()
            && self.metadata_fields == 0
            && self.sharpness.is_none()
            && self.mbid.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    Exact,
    Similar,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Group {
    pub id: usize,
    pub kind: MatchKind,
    /// 100 for exact, otherwise the lowest pairwise similarity used to link the group.
    pub score: u8,
    pub category: Category,
    /// Indices into ScanResult::files.
    pub members: Vec<usize>,
    /// For similar groups: members that are byte-identical share the same set id.
    pub exact_sets: Vec<u32>,
    /// Detector that produced the group, e.g. "content", "photo", "audio".
    pub detector: String,
}

impl Group {
    pub fn size_total(&self, files: &[FileEntry]) -> u64 {
        self.members.iter().map(|&i| files[i].size).sum()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanStats {
    pub files_seen: u64,
    pub bytes_seen: u64,
    pub candidates_after_size: u64,
    pub partial_hashed: u64,
    pub full_hashed: u64,
    pub bytes_hashed: u64,
    pub cache_hits: u64,
    pub analyzed_media: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanResult {
    pub options_roots: Vec<Root>,
    pub files: Vec<FileEntry>,
    pub groups: Vec<Group>,
    /// Sets of paths that are already hardlinks to the same inode.
    pub already_linked: Vec<Vec<usize>>,
    pub errors: Vec<(PathBuf, String)>,
    pub notes: Vec<String>,
    pub stats: ScanStats,
    /// Folders whose whole contents duplicate another folder.
    #[serde(default)]
    pub folders: Vec<FolderGroup>,
}

/// Folders with identical contents (every file inside has a byte-identical twin in each of the others).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderGroup {
    pub dirs: Vec<PathBuf>,
    /// Files in each folder.
    pub files: u64,
    /// Bytes in each folder.
    pub bytes: u64,
}

impl ScanResult {
    /// Makes the files' paths share their folders. Paths read from a file or a listing each
    /// come with a folder of their own; a scan of this computer shares them already.
    pub fn share_folders(&mut self) {
        crate::filepath::share_folders(self.files.iter_mut().map(|f| &mut f.path));
    }

    /// Bytes reclaimable if every group kept exactly one copy.
    pub fn reclaimable(&self) -> u64 {
        self.groups
            .iter()
            .filter(|g| g.detector != "name")
            .map(|g| {
                let total = g.size_total(&self.files);
                let max = g.members.iter().map(|&i| self.files[i].size).max().unwrap_or(0);
                total - max
            })
            .sum()
    }

    /// After files were moved, deleted or linked: a folder holding any of them is no longer a
    /// whole copy, so it leaves its folder group, and groups left with one folder are dropped.
    pub fn forget_changed_folders(&mut self, changed: impl IntoIterator<Item = usize>) {
        if self.folders.is_empty() {
            return;
        }
        let dirs: std::collections::HashSet<&std::path::Path> = self.folders.iter().flat_map(|g| g.dirs.iter().map(|d| d.as_path())).collect();
        let mut gone: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for f in changed {
            let Some(e) = self.files.get(f) else { continue };
            for a in e.path.dir().ancestors() {
                if dirs.contains(a) {
                    gone.insert(a.to_path_buf());
                }
            }
        }
        if gone.is_empty() {
            return;
        }
        for g in &mut self.folders {
            g.dirs.retain(|d| !gone.contains(d));
        }
        self.folders.retain(|g| g.dirs.len() >= 2);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    Walking,
    SizeBucketing,
    PartialHash,
    FullHash,
    Photos,
    Music,
    Videos,
    Documents,
    Grouping,
    Done,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Walking => "Finding files",
            Stage::SizeBucketing => "Grouping by size",
            Stage::PartialHash => "Quick fingerprint",
            Stage::FullHash => "Full content hash",
            Stage::Photos => "Analyzing photos",
            Stage::Music => "Analyzing music",
            Stage::Videos => "Analyzing videos",
            Stage::Documents => "Analyzing documents",
            Stage::Grouping => "Building groups",
            Stage::Done => "Done",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
    pub bytes: u64,
    pub files_seen: u64,
}

pub fn fmt_size(b: u64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{} B", b)
    } else {
        format!("{:.1} {}", v, U[i])
    }
}

#[cfg(test)]
mod json_tests {
    use super::*;

    fn entry(media: MediaInfo) -> FileEntry {
        FileEntry {
            path: std::path::Path::new("/x/a.jpg").into(),
            size: 1,
            dev: 1,
            ino: 2,
            nlink: 1,
            mtime_ns: 0,
            ctime_ns: 0,
            mode: 0o644,
            category: Category::Photo,
            reference: false,
            root: 0,
            media: media.into(),
            remote_hashes: Box::default(),
        }
    }

    /// MediaInfo as Deduper 0.2.7 declared it: `metadata_fields` required.
    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct OldMediaInfo {
        width: Option<u32>,
        title: Option<String>,
        metadata_fields: u32,
    }

    #[test]
    fn empty_media_facts_are_left_out_and_files_still_read_back() {
        let plain = serde_json::to_string(&entry(MediaInfo::default())).unwrap();
        assert!(!plain.contains("media") && !plain.contains("null"), "{}", plain);
        let back: FileEntry = serde_json::from_str(&plain).unwrap();
        assert!(back.media.is_empty());

        let photo = entry(MediaInfo { width: Some(640), metadata_fields: 0, ..Default::default() });
        let txt = serde_json::to_string(&photo).unwrap();
        assert!(!txt.contains("null") && txt.contains("\"metadata_fields\":0"), "{}", txt);
        let back: FileEntry = serde_json::from_str(&txt).unwrap();
        assert_eq!(back.media.width, Some(640));
        // An older Deduper can still read the media block.
        let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
        let old: OldMediaInfo = serde_json::from_value(v["media"].clone()).unwrap();
        assert_eq!(old.width, Some(640));
        // And files written by an older Deduper (every field, nulls included) still read.
        let old_txt = r#"{"path":"/x/a.jpg","size":1,"dev":1,"ino":2,"nlink":1,"mtime_ns":0,"ctime_ns":0,"mode":420,"category":"photo","reference":false,"root":0,"media":{"width":null,"height":null,"duration_s":null,"bitrate_kbps":null,"lossless":null,"title":null,"artist":null,"taken":null,"metadata_fields":0,"sharpness":null,"mbid":null}}"#;
        let back: FileEntry = serde_json::from_str(old_txt).unwrap();
        assert!(back.media.is_empty());
    }
}
