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
pub const PHOTO_VERSION: i64 = 7;

/// Bump when only video fingerprints change (4: frames that failed to decode or show nothing,
/// such as black screens, are marked instead of hashed or left out).
pub const VIDEO_VERSION: i64 = 4;

/// Kinds whose prints carry their own version; every other kind uses `ALGO_VERSION`.
const OWN_VERSIONS: [(Kind, i64); 3] = [(Kind::Doc, DOC_VERSION), (Kind::Photo, PHOTO_VERSION), (Kind::Video, VIDEO_VERSION)];

/// The version a row of this kind must carry to be used.
pub fn version(kind: i64) -> i64 {
    OWN_VERSIONS.iter().find(|(k, _)| *k as i64 == kind).map_or(ALGO_VERSION, |&(_, v)| v)
}

/// `version(kind)` in SQL, from the same table.
fn version_sql() -> String {
    let cases: String = OWN_VERSIONS.iter().map(|&(k, v)| format!(" WHEN {} THEN {}", k as i64, v)).collect();
    format!("CASE kind{} ELSE {} END", cases, ALGO_VERSION)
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
    /// Rows written by `flush`, for `maintain`'s running row count.
    written: std::sync::atomic::AtomicI64,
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
        Cache {
            conn: conn.map(Mutex::new),
            pending: Mutex::default(),
            loaded: Mutex::default(),
            touched: Mutex::default(),
            written: Default::default(),
            now: unix_now(),
        }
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

    /// Load the cached rows of the given files, before the scan reads any. A scan that wants few of
    /// the cache's rows looks each file up; one that wants many reads the table once, which costs
    /// about as much as looking up a thirtieth of its rows (0.23 µs a row against 7.7 µs a file,
    /// measured on a full cache).
    pub fn preload<'a>(&self, files: impl IntoIterator<Item = &'a FileEntry>) {
        let Some(conn) = &self.conn else { return };
        let conn = conn.lock().unwrap();
        let wanted: std::collections::HashSet<Key> = files.into_iter().map(key).collect();
        if wanted.is_empty() {
            return;
        }
        // Rows at the last housekeeping; unknown before the first, then read the table.
        let rows: Option<i64> = conn.query_row("SELECT value FROM meta WHERE key = 'rows'", [], |r| r.get::<_, String>(0)).ok().and_then(|v| v.parse().ok());
        let mut map = self.loaded.lock().unwrap();
        let ver = version_sql();
        if rows.is_some_and(|n| (wanted.len() as i64).saturating_mul(LOOKUP_COST) < n) {
            let sql = format!("SELECT kind, value, seen FROM fp WHERE dev = ?1 AND ino = ?2 AND size = ?3 AND mtime = ?4 AND ctime = ?5 AND ver = {}", ver);
            let Ok(mut st) = conn.prepare(&sql) else { return };
            for k in wanted {
                let Ok(mut found) = st.query(params![k.0 as i64, k.1 as i64, k.2 as i64, k.3, k.4]) else { continue };
                while let Ok(Some(r)) = found.next() {
                    if let (Ok(kind), Ok(v), Ok(seen)) = (r.get::<_, i64>(0), r.get::<_, Vec<u8>>(1), r.get::<_, Option<i64>>(2)) {
                        map.insert((k, kind), (v, seen.unwrap_or(0)));
                    }
                }
            }
            return;
        }
        let Ok(mut st) = conn.prepare(&format!("SELECT dev, ino, size, mtime, ctime, kind, value, seen FROM fp WHERE ver = {}", ver)) else { return };
        let Ok(mut all) = st.query([]) else { return };
        while let Ok(Some(r)) = all.next() {
            let k =
                || -> rusqlite::Result<Key> { Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as u64, r.get(3)?, r.get(4)?)) };
            // The value is copied out only for rows this scan wants.
            let Ok(k) = k() else { continue };
            if wanted.contains(&k) {
                if let (Ok(kind), Ok(v), Ok(seen)) = (r.get::<_, i64>(5), r.get::<_, Vec<u8>>(6), r.get::<_, Option<i64>>(7)) {
                    map.insert((k, kind), (v, seen.unwrap_or(0)));
                }
            }
        }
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
                    self.written.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
        let mut gone = conn.execute("DELETE FROM fp WHERE seen < ?1", params![self.now - KEEP_SECS]).unwrap_or(0) as i64;
        let versions = version_sql();
        let pruned: Option<String> = conn.query_row("SELECT value FROM meta WHERE key = 'versions'", [], |r| r.get(0)).ok();
        if pruned.as_deref() != Some(versions.as_str()) {
            gone += conn.execute(&format!("DELETE FROM fp WHERE ver != {}", version_sql()), []).unwrap_or(0) as i64;
            let _ = conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('versions', ?1)", params![versions]);
        }
        // A running count: the last one, plus rows written, minus rows deleted. It can only run high
        // (a rewritten row counts again), so the rows are counted for real (walking the `seen`
        // index) only when it nears the cap, or when there is no last count.
        let known: Option<i64> = conn.query_row("SELECT value FROM meta WHERE key = 'rows'", [], |r| r.get::<_, String>(0)).ok().and_then(|v| v.parse().ok());
        let written = self.written.swap(0, std::sync::atomic::Ordering::Relaxed);
        let rows = match known.map(|n| (n + written - gone).max(0)) {
            Some(n) if n <= MAX_ROWS => n,
            _ => conn.query_row("SELECT COUNT(*) FROM fp INDEXED BY fp_seen", [], |r| r.get(0)).unwrap_or(0),
        };
        let rows = if rows > MAX_ROWS {
            let _ = conn.execute("DELETE FROM fp WHERE rowid IN (SELECT rowid FROM fp ORDER BY seen ASC LIMIT ?1)", params![rows / 2]);
            rows - rows / 2
        } else {
            rows
        };
        // For `preload`, so it can choose without counting.
        let _ = conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('rows', ?1)", params![rows.to_string()]);
    }
}

/// A file looked up costs about as much as this many rows read in a pass over the table.
const LOOKUP_COST: i64 = 32;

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
            path: std::path::PathBuf::from(format!("/x/{}", ino)).into(),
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
            remote_hashes: Box::default(),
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

    #[test]
    fn few_files_are_looked_up_and_many_read_in_one_pass_with_the_same_rows() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("cache.db");
        {
            let c = Cache::open(&db);
            for ino in 1..=200 {
                c.put(&file(ino), Kind::Full, vec![ino as u8]);
                c.put(&file(ino), Kind::Media, vec![1, ino as u8]);
            }
            c.flush();
            c.maintain();
        }
        // An older build's document print for file 1 must be skipped either way.
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute("INSERT INTO fp VALUES(1, 1, 10, 0, 0, ?1, ?2, x'09', 0)", params![Kind::Doc as i64, DOC_VERSION - 1])
            .unwrap();
        for wanted in [vec![file(1), file(7)], (1..=200).map(file).collect::<Vec<_>>()] {
            let c = Cache::open(&db);
            c.preload(&wanted);
            assert_eq!(c.get(&file(1), Kind::Full), Some(vec![1]));
            assert_eq!(c.get(&file(7), Kind::Media), Some(vec![1, 7]));
            assert_eq!(c.get(&file(1), Kind::Doc), None, "an old document print was used");
            assert_eq!(c.get(&file(999), Kind::Full), None);
            assert_eq!(c.loaded.lock().unwrap().len(), wanted.len() * 2, "rows of files not asked for were loaded");
        }
    }
}
