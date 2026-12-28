//! What is known about every source file, kept in memory and saved to SQLite.
//!
//! Whether data is on the SSD is never recorded here: the file system is the only authority on
//! that, so a crash can at worst lose the last few "last used" times.

use crate::{
    paths::key,
    reconcile::{Known, Version},
};
use rusqlite::{params, Connection, Result};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Path on the source, in its original case.
    pub path: String,
    pub known: Known,
    /// Seconds since 1970; 0 if never.
    pub last_use: u64,
    /// Whether a program opened it since it was last copied.
    pub used: bool,
}

pub struct Store {
    db: Connection,
    records: HashMap<String, Record>,
    /// Key of the place in the cache -> key of the source, only for renamed files.
    moved: HashMap<String, String>,
    unsaved: HashSet<String>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS files (
                src TEXT PRIMARY KEY, path TEXT NOT NULL, place TEXT, size INTEGER NOT NULL,
                modified INTEGER NOT NULL, last_use INTEGER NOT NULL, used INTEGER NOT NULL
            ) WITHOUT ROWID;",
        )?;
        let mut store = Self { db, records: HashMap::new(), moved: HashMap::new(), unsaved: HashSet::new() };
        {
            let mut rows = store.db.prepare("SELECT src, path, place, size, modified, last_use, used FROM files")?;
            let rows = rows.query_map([], |r| {
                let version = Version { size: r.get::<_, i64>(3)? as u64, modified: r.get(4)? };
                Ok((r.get(0)?, Record { path: r.get(1)?, known: Known { version, place: r.get(2)? }, last_use: r.get::<_, i64>(5)? as u64, used: r.get(6)? }))
            })?;
            store.records = rows.collect::<Result<_>>()?;
        }
        for (src, r) in &store.records {
            store.moved.extend(r.known.place.as_deref().map(key).filter(|p| p != src).map(|p| (p, src.clone())));
        }
        Ok(store)
    }

    pub fn records(&self) -> &HashMap<String, Record> {
        &self.records
    }

    pub fn get(&self, src: &str) -> Option<&Record> {
        self.records.get(src)
    }

    /// Key of the source file shown at `place` in the cache.
    pub fn source_of(&self, place: &str) -> Option<&str> {
        let place = key(place);
        if let Some(src) = self.moved.get(&place) {
            return Some(src);
        }
        let (src, r) = self.records.get_key_value(&place)?;
        (r.known.place.as_deref().map(key).as_ref() == Some(&place)).then_some(src)
    }

    pub fn put(&mut self, src: &str, record: Record) {
        self.unlink(src);
        self.moved.extend(record.known.place.as_deref().map(key).filter(|p| p != src).map(|p| (p, src.to_string())));
        self.records.insert(src.to_string(), record);
        self.unsaved.insert(src.to_string());
    }

    pub fn update(&mut self, src: &str, change: impl FnOnce(&mut Record)) {
        if let Some(mut r) = self.records.get(src).cloned() {
            change(&mut r);
            self.put(src, r);
        }
    }

    pub fn forget(&mut self, src: &str) {
        self.unlink(src);
        self.records.remove(src);
        self.unsaved.insert(src.to_string());
    }

    fn unlink(&mut self, src: &str) {
        if let Some(place) = self.records.get(src).and_then(|r| r.known.place.as_deref()).map(key) {
            if self.moved.get(&place).is_some_and(|s| s == src) {
                self.moved.remove(&place);
            }
        }
    }

    /// Writes every change since the last call, in one transaction.
    pub fn save(&mut self) -> Result<()> {
        if self.unsaved.is_empty() {
            return Ok(());
        }
        let tx = self.db.transaction()?;
        {
            let mut put = tx.prepare_cached("REPLACE INTO files (src, path, place, size, modified, last_use, used) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            let mut delete = tx.prepare_cached("DELETE FROM files WHERE src = ?1")?;
            for src in &self.unsaved {
                match self.records.get(src) {
                    Some(r) => put.execute(params![src, r.path, r.known.place, r.known.version.size as i64, r.known.version.modified, r.last_use as i64, r.used])?,
                    None => delete.execute([src])?,
                };
            }
        }
        tx.commit()?;
        self.unsaved.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(path: &str, place: Option<&str>) -> Record {
        Record { path: path.into(), known: Known { version: Version { size: 7, modified: 133_000_000_000_000_000 }, place: place.map(Into::into) }, last_use: 5, used: true }
    }

    #[test]
    fn survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.db");
        let mut s = Store::open(&file).unwrap();
        s.put("a\\f", record("A\\F", Some("A\\F")));
        s.put("a\\g", record("a\\g", None));
        s.put("a\\h", record("a\\h", Some("b\\Moved")));
        s.put("a\\x", record("a\\x", Some("a\\x")));
        s.save().unwrap();
        s.forget("a\\x");
        s.save().unwrap();
        let expected = s.records().clone();
        drop(s);
        let s = Store::open(&file).unwrap();
        assert_eq!(s.records(), &expected);
        assert_eq!(s.records().len(), 3);
        assert_eq!(s.source_of("B\\moved"), Some("a\\h"));
    }

    #[test]
    fn unsaved_changes_are_lost_but_the_file_stays_valid() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.db");
        let mut s = Store::open(&file).unwrap();
        s.put("a", record("a", Some("a")));
        s.save().unwrap();
        s.put("b", record("b", Some("b")));
        drop(s);
        assert_eq!(Store::open(&file).unwrap().records().len(), 1);
    }

    #[test]
    fn places_follow_renames_and_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(&dir.path().join("t.db")).unwrap();
        s.put("a", record("a", Some("a")));
        s.put("b", record("b", Some("b")));
        assert_eq!(s.source_of("A"), Some("a"));
        s.update("a", |r| r.known.place = Some("c".into()));
        assert_eq!((s.source_of("a"), s.source_of("c")), (None, Some("a")));
        // b takes the old place of a: both must be found where they are now.
        s.update("b", |r| r.known.place = Some("a".into()));
        assert_eq!((s.source_of("a"), s.source_of("b"), s.source_of("c")), (Some("b"), None, Some("a")));
        s.update("b", |r| r.known.place = None);
        assert_eq!(s.source_of("a"), None);
        s.forget("a");
        assert_eq!(s.source_of("c"), None);
    }
}
