//! Fingerprint cache keyed by file identity. A changed file gets a new key, so stale rows are never used.
use crate::model::FileEntry;
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// Bump when every fingerprint changes; old rows are then ignored.
pub const ALGO_VERSION: i64 = 3;
/// Bump when only document fingerprints change (4: every format compared on the same span of
/// words), so other kinds keep their cached prints.
pub const DOC_VERSION: i64 = 4;
/// Bump when only photo fingerprints change (5: prints of the mirrored and rotated photo, and
/// 256-bit detail hashes; 6: JPEGs decoded at reduced scale before shrinking).
/// Media rows of photos are recomputed with them.
pub const PHOTO_VERSION: i64 = 6;

/// The version a row of this kind must carry to be used.
pub fn version(kind: i64) -> i64 {
    if kind == Kind::Doc as i64 {
        DOC_VERSION
    } else if kind == Kind::Photo as i64 {
        PHOTO_VERSION
    } else {
        ALGO_VERSION
    }
}

/// SQL for `version(kind)` (keep in step with it).
fn version_sql() -> String {
    format!("CASE kind WHEN {} THEN {} WHEN {} THEN {} ELSE {} END", Kind::Doc as i64, DOC_VERSION, Kind::Photo as i64, PHOTO_VERSION, ALGO_VERSION)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Partial = 1,
    Full = 2,
    Photo = 3,
    Audio = 4,
    Video = 5,
    Doc = 6,
    Media = 7,
}

type Key = (u64, u64, u64, i64, i64);

pub struct Cache {
    conn: Option<Mutex<Connection>>,
    pending: Mutex<Vec<(Key, Kind, Vec<u8>)>>,
    /// Preloaded rows: value and when the row was last seen.
    loaded: Mutex<HashMap<(Key, i64), (Vec<u8>, i64)>>,
    /// Rows used in this scan whose last-seen time is stale; `flush` brings it up to date.
    touched: Mutex<Vec<(Key, i64)>>,
    now: i64,
}

/// Rows not seen for this long are pruned.
const KEEP_SECS: i64 = 30 * 86400;
/// A row used in a scan gets its last-seen time rewritten when it is older than this (not on
/// every use, so a warm rescan writes almost nothing).
const REFRESH_SECS: i64 = 7 * 86400;

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn key(f: &FileEntry) -> Key {
    (f.dev, f.ino, f.size, f.mtime_ns, f.ctime_ns)
}

impl Cache {
    pub fn disabled() -> Self {
        Cache::with(None)
    }

    fn with(conn: Option<Connection>) -> Self {
        Cache { conn: conn.map(Mutex::new), pending: Mutex::default(), loaded: Mutex::default(), touched: Mutex::default(), now: unix_now() }
    }

    pub fn open(path: &Path) -> Self {
        let open = || -> rusqlite::Result<Connection> {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let c = Connection::open(path)?;
            c.execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
                 CREATE TABLE IF NOT EXISTS fp(
                   dev INTEGER, ino INTEGER, size INTEGER, mtime INTEGER, ctime INTEGER,
                   kind INTEGER, ver INTEGER, value BLOB, seen INTEGER,
                   PRIMARY KEY(dev, ino, size, mtime, ctime, kind));
                 CREATE INDEX IF NOT EXISTS fp_seen ON fp(seen);
                 CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);",
            )?;
            Ok(c)
        };
        match open() {
            Ok(c) => Cache::with(Some(c)),
            Err(_) => Cache::disabled(),
        }
    }

    /// Load every cached row for the given files in one pass (fast path for re-scans).
    pub fn preload(&self, files: &[FileEntry]) {
        let Some(conn) = &self.conn else { return };
        let conn = conn.lock().unwrap();
        let wanted: std::collections::HashSet<Key> = files.iter().map(key).collect();
        let mut map = self.loaded.lock().unwrap();
        if let Ok(mut st) = conn.prepare(&format!("SELECT dev, ino, size, mtime, ctime, kind, value, seen FROM fp WHERE ver = {}", version_sql())) {
            let rows = st.query_map([], |r| {
                Ok((
                    (r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as u64, r.get(3)?, r.get(4)?),
                    r.get::<_, i64>(5)?,
                    r.get::<_, Vec<u8>>(6)?,
                    r.get::<_, Option<i64>>(7)?.unwrap_or(0),
                ))
            });
            if let Ok(rows) = rows {
                for (k, kind, v, seen) in rows.flatten() {
                    if wanted.contains(&k) {
                        map.insert((k, kind), (v, seen));
                    }
                }
            }
        };
    }

    pub fn get(&self, f: &FileEntry, kind: Kind) -> Option<Vec<u8>> {
        self.conn.as_ref()?;
        let k = (key(f), kind as i64);
        let mut loaded = self.loaded.lock().unwrap();
        let (v, seen) = loaded.get_mut(&k)?;
        if *seen < self.now - REFRESH_SECS {
            // Still in use: keep it from being pruned as unseen.
            *seen = self.now;
            self.touched.lock().unwrap().push(k);
        }
        Some(v.clone())
    }

    pub fn put(&self, f: &FileEntry, kind: Kind, value: Vec<u8>) {
        if self.conn.is_some() {
            self.pending.lock().unwrap().push((key(f), kind, value));
        }
    }

    pub fn flush(&self) {
        let Some(conn) = &self.conn else { return };
        let mut pending = std::mem::take(&mut *self.pending.lock().unwrap());
        let touched = std::mem::take(&mut *self.touched.lock().unwrap());
        if pending.is_empty() && touched.is_empty() {
            return;
        }
        let mut conn = conn.lock().unwrap();
        let now = self.now;
        if let Ok(tx) = conn.transaction() {
            {
                let mut st =
                    match tx.prepare("INSERT OR REPLACE INTO fp(dev, ino, size, mtime, ctime, kind, ver, value, seen) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)") {
                        Ok(s) => s,
                        Err(_) => return,
                    };
                for ((d, i, s, m, c), kind, v) in pending.drain(..) {
                    let _ = st.execute(params![d as i64, i as i64, s as i64, m, c, kind as i64, version(kind as i64), v, now]);
                }
                if let Ok(mut up) = tx.prepare("UPDATE fp SET seen = ?7 WHERE dev = ?1 AND ino = ?2 AND size = ?3 AND mtime = ?4 AND ctime = ?5 AND kind = ?6")
                {
                    for ((d, i, s, m, c), kind) in touched {
                        let _ = up.execute(params![d as i64, i as i64, s as i64, m, c, kind, now]);
                    }
                }
            }
            let _ = tx.commit();
        };
    }

    /// Housekeeping, once per scan after the last `flush`: drop rows not seen for 30 days, rows of
    /// old algorithm versions (only when the versions changed since the last time), and the least
    /// recently seen half past the size cap. Freed pages are reused by later writes; the file is
    /// not compacted here (`clear` does that), so a scan never pays for a VACUUM.
    pub fn maintain(&self) {
        let Some(conn) = &self.conn else { return };
        let conn = conn.lock().unwrap();
        let _ = conn.execute("DELETE FROM fp WHERE seen < ?1", params![self.now - KEEP_SECS]);
        let versions = format!("{}/{}/{}", ALGO_VERSION, DOC_VERSION, PHOTO_VERSION);
        let pruned: Option<String> = conn.query_row("SELECT value FROM meta WHERE key = 'versions'", [], |r| r.get(0)).ok();
        if pruned.as_deref() != Some(versions.as_str()) {
            let _ = conn.execute(&format!("DELETE FROM fp WHERE ver != {}", version_sql()), []);
            let _ = conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('versions', ?1)", params![versions]);
        }
        // Counting walks the small `seen` index, not the table.
        let rows: i64 = conn.query_row("SELECT COUNT(*) FROM fp INDEXED BY fp_seen", [], |r| r.get(0)).unwrap_or(0);
        if rows > MAX_ROWS {
            let _ = conn.execute("DELETE FROM fp WHERE rowid IN (SELECT rowid FROM fp ORDER BY seen ASC LIMIT ?1)", params![rows / 2]);
        }
    }
}

/// Rows kept before the cache trims itself (about 1.5 million files' worth, a few hundred MB).
pub const MAX_ROWS: i64 = 3_000_000;

/// (rows, bytes on disk) of the fingerprint cache.
pub fn stats(path: &Path) -> (i64, u64) {
    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) + std::fs::metadata(path.with_extension("db-wal")).map(|m| m.len()).unwrap_or(0);
    let rows = rusqlite::Connection::open(path).and_then(|c| c.query_row("SELECT COUNT(*) FROM fp", [], |r| r.get(0))).unwrap_or(0);
    (rows, bytes)
}

/// Delete every cached fingerprint and shrink the file.
pub fn clear(path: &Path) -> anyhow::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let c = rusqlite::Connection::open(path)?;
    c.execute("DELETE FROM fp", [])?;
    c.execute_batch("VACUUM")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileEntry;

    fn file(ino: u64) -> FileEntry {
        FileEntry {
            path: format!("/x/{}", ino).into(),
            size: 10,
            dev: 1,
            ino,
            nlink: 1,
            mtime_ns: 0,
            ctime_ns: 0,
            mode: 0o644,
            category: crate::model::Category::Document,
            reference: false,
            root: 0,
            media: Default::default(),
            remote_hashes: vec![],
        }
    }

    #[test]
    fn a_document_version_bump_keeps_other_kinds() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("cache.db");
        {
            let c = Cache::open(&db);
            c.put(&file(1), Kind::Photo, vec![1]);
            c.put(&file(1), Kind::Doc, vec![2]);
            c.flush();
        }
        // Rewrite the document row as if an older build had stored it.
        rusqlite::Connection::open(&db).unwrap().execute("UPDATE fp SET ver = ?1 WHERE kind = ?2", params![DOC_VERSION - 1, Kind::Doc as i64]).unwrap();
        let c = Cache::open(&db);
        c.preload(&[file(1)]);
        assert_eq!(c.get(&file(1), Kind::Photo), Some(vec![1]));
        assert_eq!(c.get(&file(1), Kind::Doc), None, "a stale document print was used");
        // The housekeeping after the scan prunes it.
        c.put(&file(2), Kind::Photo, vec![3]);
        c.flush();
        c.maintain();
        let n: i64 =
            rusqlite::Connection::open(&db).unwrap().query_row("SELECT COUNT(*) FROM fp WHERE kind = ?1", params![Kind::Doc as i64], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn rows_in_use_are_not_pruned_as_unseen() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("cache.db");
        {
            let c = Cache::open(&db);
            c.put(&file(1), Kind::Full, vec![1]);
            c.put(&file(2), Kind::Full, vec![2]);
            c.flush();
        }
        // Both rows were last written 29 days ago.
        let old = unix_now() - 29 * 86400;
        rusqlite::Connection::open(&db).unwrap().execute("UPDATE fp SET seen = ?1", params![old]).unwrap();
        // A scan uses file 1 only. Nothing new is computed, yet the use is recorded.
        let c = Cache::open(&db);
        c.preload(&[file(1), file(2)]);
        assert_eq!(c.get(&file(1), Kind::Full), Some(vec![1]));
        c.flush();
        let seen =
            |ino: i64| -> i64 { rusqlite::Connection::open(&db).unwrap().query_row("SELECT seen FROM fp WHERE ino = ?1", params![ino], |r| r.get(0)).unwrap() };
        assert!(seen(1) > old + 86400, "a used row kept its old last-seen time");
        assert_eq!(seen(2), old, "an unused row was touched");
    }
}
