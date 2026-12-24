//! A file's path, stored as its folder and its name. The files of one folder share a single copy
//! of the folder's path, so a scan holds each folder once instead of once per file.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct FilePath {
    dir: Arc<PathBuf>,
    name: Box<OsStr>,
}

impl FilePath {
    /// `name` inside `dir`; files of one folder should share `dir` (see `Folders`).
    pub fn new(dir: Arc<PathBuf>, name: &OsStr) -> Self {
        FilePath { dir, name: name.into() }
    }

    /// A path with a folder of its own: for paths that arrive one at a time.
    pub fn from_path(p: &Path) -> Self {
        let (dir, name) = split(p);
        FilePath { dir: Arc::new(dir.to_path_buf()), name: name.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn name(&self) -> &OsStr {
        &self.name
    }

    /// The whole path, built on each call.
    pub fn to_path_buf(&self) -> PathBuf {
        let mut p = PathBuf::with_capacity(self.dir.as_os_str().len() + 1 + self.name.len());
        p.push(&*self.dir);
        p.push(&*self.name);
        p
    }

    pub fn file_name(&self) -> Option<&OsStr> {
        Some(&self.name)
    }

    pub fn parent(&self) -> Option<&Path> {
        Some(&self.dir)
    }

    pub fn extension(&self) -> Option<&OsStr> {
        Path::new(&*self.name).extension()
    }

    pub fn file_stem(&self) -> Option<&OsStr> {
        Path::new(&*self.name).file_stem()
    }

    pub fn starts_with(&self, base: impl AsRef<Path>) -> bool {
        let base = base.as_ref();
        self.dir.starts_with(base) || self.to_path_buf() == base
    }

    pub fn ends_with(&self, tail: impl AsRef<Path>) -> bool {
        self.to_path_buf().ends_with(tail)
    }

    pub fn to_string_lossy(&self) -> std::borrow::Cow<'static, str> {
        self.to_path_buf().to_string_lossy().into_owned().into()
    }

    /// For `format!` and friends, like `Path::display`.
    pub fn display(&self) -> &Self {
        self
    }

    fn components(&self) -> impl Iterator<Item = Component<'_>> {
        self.dir.components().chain(std::iter::once(Component::Normal(&self.name)))
    }
}

/// Splits a path into its folder and its name (a bare name has the empty folder).
fn split(p: &Path) -> (&Path, &OsStr) {
    match (p.parent(), p.file_name()) {
        (Some(d), Some(n)) => (d, n),
        _ => (Path::new(""), p.as_os_str()),
    }
}

impl fmt::Display for FilePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.to_path_buf().display(), f)
    }
}

impl fmt::Debug for FilePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.to_path_buf(), f)
    }
}

impl PartialEq for FilePath {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && (Arc::ptr_eq(&self.dir, &other.dir) || self.dir == other.dir)
    }
}

impl Eq for FilePath {}

impl PartialEq<Path> for FilePath {
    fn eq(&self, other: &Path) -> bool {
        let (dir, name) = split(other);
        *self.name == *name && self.dir.as_path() == dir
    }
}

impl PartialEq<PathBuf> for FilePath {
    fn eq(&self, other: &PathBuf) -> bool {
        *self == **other
    }
}

/// The same order as the whole paths have.
impl Ord for FilePath {
    fn cmp(&self, other: &Self) -> Ordering {
        if Arc::ptr_eq(&self.dir, &other.dir) {
            return self.name.cmp(&other.name);
        }
        self.components().cmp(other.components())
    }
}

impl PartialOrd for FilePath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl std::hash::Hash for FilePath {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.dir.hash(h);
        self.name.hash(h);
    }
}

impl From<&Path> for FilePath {
    fn from(p: &Path) -> Self {
        FilePath::from_path(p)
    }
}

impl From<PathBuf> for FilePath {
    fn from(p: PathBuf) -> Self {
        FilePath::from_path(&p)
    }
}

/// Written as the whole path, as before.
impl Serialize for FilePath {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_path_buf().serialize(s)
    }
}

impl<'de> Deserialize<'de> for FilePath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        PathBuf::deserialize(d).map(FilePath::from)
    }
}

/// Hands out one shared copy of each folder's path.
#[derive(Default)]
pub struct Folders(HashMap<PathBuf, Arc<PathBuf>>);

impl Folders {
    pub fn get(&mut self, dir: &Path) -> Arc<PathBuf> {
        if let Some(a) = self.0.get(dir) {
            return a.clone();
        }
        let a = Arc::new(dir.to_path_buf());
        self.0.insert(dir.to_path_buf(), a.clone());
        a
    }

    /// `p`, with its folder shared with the other paths given here.
    pub fn path(&mut self, p: &Path) -> FilePath {
        let (dir, name) = split(p);
        FilePath::new(self.get(dir), name)
    }
}

/// Makes the files' paths share their folders: paths read from JSON each come with a copy.
pub fn share_folders<'a>(paths: impl Iterator<Item = &'a mut FilePath>) {
    let mut seen: std::collections::HashSet<Arc<PathBuf>> = std::collections::HashSet::new();
    for p in paths {
        match seen.get(&p.dir) {
            Some(a) => p.dir = a.clone(),
            None => {
                seen.insert(p.dir.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_like_whole_paths() {
        let mut v: Vec<FilePath> = ["/a/z", "/a/b/c", "/a/b", "/a/ba", "/ab"].iter().map(|s| FilePath::from(Path::new(s))).collect();
        v.sort();
        let got: Vec<PathBuf> = v.iter().map(|p| p.to_path_buf()).collect();
        let mut want: Vec<PathBuf> = ["/a/z", "/a/b/c", "/a/b", "/a/ba", "/ab"].iter().map(PathBuf::from).collect();
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn round_trips_and_compares_with_paths() {
        let mut f = Folders::default();
        let a = f.path(Path::new("/x/y/a.txt"));
        let b = f.path(Path::new("/x/y/b.txt"));
        assert!(Arc::ptr_eq(&a.dir, &b.dir));
        assert_eq!(a.to_path_buf(), PathBuf::from("/x/y/a.txt"));
        assert!(a == *Path::new("/x/y/a.txt"));
        assert!(a.starts_with("/x") && a.starts_with("/x/y/a.txt") && !a.starts_with("/x/y/a"));
        assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&a.to_path_buf()).unwrap());
        let back: FilePath = serde_json::from_str("\"/x/y/a.txt\"").unwrap();
        assert_eq!(back, a);
        let bare = FilePath::from(Path::new("a.txt"));
        assert_eq!(bare.to_path_buf(), PathBuf::from("a.txt"));
    }
}
