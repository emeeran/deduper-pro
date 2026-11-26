//! Fingerprint cache keyed by file identity. A changed file gets a new key, so stale rows are never used.
use crate::model::FileEntry;
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// Bump when any fingerprint algorithm changes; old rows are then ignored.
pub const ALGO_VERSION: i64 = 2;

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
    loaded: Mutex<HashMap<(Key, i64), Vec<u8>>>,
}

fn key(f: &FileEntry) -> Key {
    (f.dev, f.ino, f.size, f.mtime_ns, f.ctime_ns)
}

impl Cache {
    pub fn disabled() -> Self {
        Cache { conn: None, pending: Mutex::new(vec![]), loaded: Mutex::new(HashMap::new()) }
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
                   PRIMARY KEY(dev, ino, size, mtime, ctime, kind));",
            )?;
            Ok(c)
        };
        match open() {
            Ok(c) => Cache { conn: Some(Mutex::new(c)), pending: Mutex::new(vec![]), loaded: Mutex::new(HashMap::new()) },
            Err(_) => Cache::disabled(),
        }
    }

    /// Load every cached row for the given files in one pass (fast path for re-scans).
    pub fn preload(&self, files: &[FileEntry]) {
        let Some(conn) = &self.conn else { return };
        let conn = conn.lock().unwrap();
        let wanted: std::collections::HashSet<Key> = files.iter().map(key).collect();
        let mut map = self.loaded.lock().unwrap();
        if let Ok(mut st) = conn.prepare("SELECT dev, ino, size, mtime, ctime, kind, value FROM fp WHERE ver = ?1") {
            let rows = st.query_map(params![ALGO_VERSION], |r| {
                Ok((
                    (r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as u64, r.get(3)?, r.get(4)?),
                    r.get::<_, i64>(5)?,
                    r.get::<_, Vec<u8>>(6)?,
                ))
            });
            if let Ok(rows) = rows {
                for (k, kind, v) in rows.flatten() {
                    if wanted.contains(&k) {
                        map.insert((k, kind), v);
                    }
                }
            }
        };
    }

    pub fn get(&self, f: &FileEntry, kind: Kind) -> Option<Vec<u8>> {
        self.conn.as_ref()?;
        self.loaded.lock().unwrap().get(&(key(f), kind as i64)).cloned()
    }

    pub fn put(&self, f: &FileEntry, kind: Kind, value: Vec<u8>) {
        if self.conn.is_some() {
            self.pending.lock().unwrap().push((key(f), kind, value));
        }
    }

    pub fn flush(&self) {
        let Some(conn) = &self.conn else { return };
        let mut pending = std::mem::take(&mut *self.pending.lock().unwrap());
        if pending.is_empty() {
            return;
        }
        let mut conn = conn.lock().unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        if let Ok(tx) = conn.transaction() {
            {
                let mut st = match tx.prepare(
                    "INSERT OR REPLACE INTO fp(dev, ino, size, mtime, ctime, kind, ver, value, seen) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                ) {
                    Ok(s) => s,
                    Err(_) => return,
                };
                for ((d, i, s, m, c), kind, v) in pending.drain(..) {
                    let _ = st.execute(params![d as i64, i as i64, s as i64, m, c, kind as i64, ALGO_VERSION, v, now]);
                }
            }
            // Prune rows not refreshed for 30 days, and old algorithm versions.
            let _ = tx.execute("DELETE FROM fp WHERE seen < ?1 OR ver != ?2", params![now - 30 * 86400, ALGO_VERSION]);
            let _ = tx.commit();
        };
        // Size cap: past the limit, drop the least recently seen half.
        let rows: i64 = conn.query_row("SELECT COUNT(*) FROM fp", [], |r| r.get(0)).unwrap_or(0);
        if rows > MAX_ROWS {
            let _ = conn.execute("DELETE FROM fp WHERE rowid IN (SELECT rowid FROM fp ORDER BY seen ASC LIMIT ?1)", params![rows / 2]);
            let _ = conn.execute_batch("VACUUM");
        }
    }
}

/// Rows kept before the cache trims itself (about 1.5 million files' worth, a few hundred MB).
pub const MAX_ROWS: i64 = 3_000_000;

/// (rows, bytes on disk) of the fingerprint cache.
pub fn stats(path: &Path) -> (i64, u64) {
    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
        + std::fs::metadata(path.with_extension("db-wal")).map(|m| m.len()).unwrap_or(0);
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
