mod migrations;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};

use crate::error::{Error, Result};
use migrations::{MIGRATIONS, migrate};

/// Application id of our files: the ASCII bytes "SPCT".
pub(crate) const APPLICATION_ID: i64 = 0x5350_4354;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const STATEMENT_CACHE: usize = 64;

/// The newest schema version this build knows.
pub(crate) fn supported_version() -> i64 {
    MIGRATIONS.len() as i64
}

/// The engine database. Writes go through one connection behind a lock. Readers are
/// separate read-only connections, which WAL lets run while a write is in progress.
pub struct Database {
    path: PathBuf,
    writer: Mutex<Connection>,
}

impl Database {
    /// Opens the database, creating the file if it is missing, and applies migrations.
    /// A file that is not ours, or was made by a newer version, is refused and left as it is.
    pub fn open(path: &Path) -> Result<Self> {
        check_existing(path)?;
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(Error::invalid("could not switch the database to WAL mode"));
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        migrate(&mut conn, MIGRATIONS)?;
        Ok(Self {
            path: path.to_path_buf(),
            writer: Mutex::new(conn),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs `f` in one IMMEDIATE transaction. Commits on Ok, rolls back on Err or panic.
    pub fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        self.write_then(f, |_| {})
    }

    /// Like `write`, then calls `after` once the commit has succeeded. The writer lock is
    /// still held, so `after` runs before any other write can start.
    pub fn write_then<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
        after: impl FnOnce(&T),
    ) -> Result<T> {
        // A panic in an earlier write poisons the lock. The rollback already happened
        // when that panic unwound, so the connection is safe to use again.
        let mut conn = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        after(&value);
        Ok(value)
    }

    /// A new read-only connection.
    pub fn reader(&self) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "query_only", "ON")?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        Ok(conn)
    }
}

/// Checks an existing file before anything is changed. Uses a read-only connection so
/// that a foreign file's bytes are never touched.
fn check_existing(path: &Path) -> Result<()> {
    match fs::metadata(path) {
        Ok(meta) if meta.len() == 0 => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let read = || -> rusqlite::Result<(i64, i64, i64)> {
        let app_id = conn.query_row("PRAGMA application_id", [], |row| row.get(0))?;
        let version = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let objects = conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))?;
        Ok((app_id, version, objects))
    };
    let (app_id, version, objects) = read().map_err(|e| match e {
        rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::NotADatabase => {
            Error::NotSpotcast
        }
        other => Error::Sqlite(other),
    })?;
    // An empty file with another application id is fine: it has nothing to lose.
    if app_id != APPLICATION_ID && objects > 0 {
        return Err(Error::NotSpotcast);
    }
    let supported = MIGRATIONS.len() as i64;
    if version > supported {
        return Err(Error::NewerDatabase {
            found: version,
            supported,
        });
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// A database in a fresh temporary folder. Keep the `TempDir` alive as long as it is used.
    pub(crate) fn temp_db() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("spotcast.db")).unwrap();
        (dir, db)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::temp_db;
    use super::*;

    fn user_version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    fn schema(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
            .unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    #[test]
    fn open_sets_pragmas_and_version() {
        let (dir, db) = temp_db();
        let conn = db.reader().unwrap();
        assert_eq!(user_version(&conn), MIGRATIONS.len() as i64);
        let app_id: i64 = conn
            .query_row("PRAGMA application_id", [], |row| row.get(0))
            .unwrap();
        assert_eq!(app_id, APPLICATION_ID);
        let mode: String = db
            .writer
            .lock()
            .unwrap()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let fk: i64 = db
            .writer
            .lock()
            .unwrap()
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fk, 1);
        drop(db);
        drop(dir);
    }

    #[test]
    fn reopening_changes_nothing() {
        let (dir, db) = temp_db();
        let path = db.path().to_path_buf();
        let before = schema(&db.reader().unwrap());
        drop(db);
        let db = Database::open(&path).unwrap();
        assert_eq!(schema(&db.reader().unwrap()), before);
        assert_eq!(user_version(&db.reader().unwrap()), MIGRATIONS.len() as i64);
        drop(db);
        drop(dir);
    }

    #[test]
    fn version_one_database_upgrades_and_keeps_its_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spotcast.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrations::migrate(&mut conn, &MIGRATIONS[..1]).unwrap();
            conn.execute_batch(
                "INSERT INTO folders (path, added_at) VALUES ('folder', 0); \
                 INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                   VALUES (1, 'a.txt', 'a.txt', 'text', 1, 1); \
                 INSERT INTO sections (file_id, ord, text) VALUES (1, 0, 'hello'); \
                 INSERT INTO jobs (file_id, kind) VALUES (1, 'text');",
            )
            .unwrap();
        }
        let db = Database::open(&path).unwrap();
        let conn = db.reader().unwrap();
        assert_eq!(user_version(&conn), MIGRATIONS.len() as i64);
        for table in ["folders", "files", "sections", "jobs"] {
            let n: i64 = conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1, "{table}");
        }
        // The new vector table has a seq column, and the thumbnail table exists.
        conn.query_row("SELECT seq, scale FROM image_vectors", [], |_| Ok(()))
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(()),
                other => Err(other),
            })
            .unwrap();
        let thumbs: i64 = conn
            .query_row("SELECT count(*) FROM thumbnails", [], |r| r.get(0))
            .unwrap();
        assert_eq!(thumbs, 0);
    }

    #[test]
    fn newer_database_is_refused_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spotcast.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            conn.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.pragma_update(None, "user_version", MIGRATIONS.len() as i64 + 1)
                .unwrap();
        }
        let before = fs::read(&path).unwrap();
        match Database::open(&path) {
            Err(Error::NewerDatabase { found, supported }) => {
                assert_eq!(found, MIGRATIONS.len() as i64 + 1);
                assert_eq!(supported, MIGRATIONS.len() as i64);
            }
            other => panic!("expected NewerDatabase, got {:?}", other.err()),
        }
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn foreign_database_is_refused_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("other application id", 12345_i64),
            ("no application id", 0_i64),
        ];
        for (name, app_id) in cases {
            let path = dir.path().join(format!("{}.db", name.replace(' ', "_")));
            {
                let conn = Connection::open(&path).unwrap();
                conn.pragma_update(None, "application_id", app_id).unwrap();
                conn.execute_batch("CREATE TABLE notes (body TEXT);")
                    .unwrap();
            }
            let before = fs::read(&path).unwrap();
            assert!(
                matches!(Database::open(&path), Err(Error::NotSpotcast)),
                "{name}"
            );
            assert_eq!(fs::read(&path).unwrap(), before, "{name}");
        }
    }

    #[test]
    fn non_database_file_is_refused_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spotcast.db");
        fs::write(&path, b"this is plain text, not a database file at all\n").unwrap();
        let before = fs::read(&path).unwrap();
        assert!(matches!(Database::open(&path), Err(Error::NotSpotcast)));
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn write_rolls_back_on_error_and_next_write_works() {
        let (dir, db) = temp_db();
        let err = db.write(|tx| {
            tx.execute("INSERT INTO settings (key, value) VALUES ('a', '1')", [])?;
            Err::<(), _>(Error::Invalid("stop".into()))
        });
        assert!(err.is_err());
        let count = |db: &Database| -> i64 {
            db.reader()
                .unwrap()
                .query_row("SELECT count(*) FROM settings", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(count(&db), 0);
        db.write(|tx| {
            tx.execute("INSERT INTO settings (key, value) VALUES ('b', '2')", [])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(count(&db), 1);
        drop(db);
        drop(dir);
    }

    #[test]
    fn write_rolls_back_on_panic_and_next_write_works() {
        let (dir, db) = temp_db();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            db.write(|tx| -> Result<()> {
                tx.execute("INSERT INTO settings (key, value) VALUES ('a', '1')", [])?;
                panic!("boom");
            })
        }));
        assert!(result.is_err());
        db.write(|tx| {
            tx.execute("INSERT INTO settings (key, value) VALUES ('b', '2')", [])?;
            Ok(())
        })
        .unwrap();
        let keys: Vec<String> = {
            let conn = db.reader().unwrap();
            let mut stmt = conn
                .prepare("SELECT key FROM settings ORDER BY key")
                .unwrap();
            stmt.query_map([], |row| row.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(keys, vec!["b".to_string()]);
        drop(db);
        drop(dir);
    }

    #[test]
    fn write_then_calls_after_only_on_commit() {
        let (dir, db) = temp_db();
        let mut seen = None;
        let value = db
            .write_then(
                |tx| {
                    tx.execute("INSERT INTO settings (key, value) VALUES ('k', 'v')", [])?;
                    Ok(7)
                },
                |v| {
                    // The commit is already visible to a new reader.
                    let conn = db.reader().unwrap();
                    let n: i64 = conn
                        .query_row("SELECT count(*) FROM settings", [], |row| row.get(0))
                        .unwrap();
                    seen = Some((*v, n));
                },
            )
            .unwrap();
        assert_eq!(value, 7);
        assert_eq!(seen, Some((7, 1)));

        let mut called = false;
        let res: Result<()> =
            db.write_then(|_| Err(Error::Invalid("nope".into())), |_| called = true);
        assert!(res.is_err());
        assert!(!called);
        drop(db);
        drop(dir);
    }

    fn integrity_check(db: &Database) {
        db.write(|tx| {
            tx.execute(
                "INSERT INTO sections_fts(sections_fts, rank) VALUES('integrity-check', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn keyword_hits(db: &Database, word: &str) -> Vec<i64> {
        let conn = db.reader().unwrap();
        let mut stmt = conn
            .prepare("SELECT rowid FROM sections_fts WHERE sections_fts MATCH ?1 ORDER BY rowid")
            .unwrap();
        stmt.query_map([word], |row| row.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    /// Inserts a folder with one file and returns the file id.
    fn add_file(db: &Database, dir: &Path, name: &str) -> i64 {
        db.write(|tx| {
            let folder_id: i64 =
                match tx.query_row("SELECT id FROM folders LIMIT 1", [], |r| r.get(0)) {
                    Ok(id) => id,
                    Err(_) => crate::folders::add(tx, dir)?.id,
                };
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, ?2, ?2, 'text', 1, 1)",
                (folder_id, name),
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
    }

    fn add_section(db: &Database, file_id: i64, ord: i64, text: &str) -> i64 {
        db.write(|tx| {
            tx.execute(
                "INSERT INTO sections (file_id, ord, text) VALUES (?1, ?2, ?3)",
                (file_id, ord, text),
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
    }

    #[test]
    fn keyword_index_follows_insert_update_and_delete() {
        let (dir, db) = temp_db();
        let file = add_file(&db, dir.path(), "a.txt");
        let section = add_section(&db, file, 0, "the quick brown fox");
        assert_eq!(keyword_hits(&db, "quick"), vec![section]);
        integrity_check(&db);

        db.write(|tx| {
            tx.execute(
                "UPDATE sections SET text = 'slow green turtle' WHERE id = ?1",
                [section],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(keyword_hits(&db, "quick").is_empty());
        assert_eq!(keyword_hits(&db, "turtle"), vec![section]);
        integrity_check(&db);

        db.write(|tx| {
            tx.execute("DELETE FROM sections WHERE id = ?1", [section])?;
            Ok(())
        })
        .unwrap();
        assert!(keyword_hits(&db, "turtle").is_empty());
        integrity_check(&db);
    }

    #[test]
    fn keyword_index_follows_file_and_folder_cascades() {
        let (dir, db) = temp_db();
        let first = add_file(&db, dir.path(), "first.txt");
        add_section(&db, first, 0, "alpha beta");
        let second = add_file(&db, dir.path(), "second.txt");
        add_section(&db, second, 0, "alpha gamma");
        assert_eq!(keyword_hits(&db, "alpha").len(), 2);

        db.write(|tx| {
            tx.execute("DELETE FROM files WHERE id = ?1", [first])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(keyword_hits(&db, "alpha").len(), 1);
        assert!(keyword_hits(&db, "beta").is_empty());
        integrity_check(&db);

        let folder_id: i64 = db
            .reader()
            .unwrap()
            .query_row("SELECT id FROM folders", [], |r| r.get(0))
            .unwrap();
        db.write(|tx| crate::folders::remove(tx, folder_id).map(|_| ()))
            .unwrap();
        assert!(keyword_hits(&db, "alpha").is_empty());
        integrity_check(&db);
    }

    #[test]
    fn file_ids_are_not_reused() {
        let (dir, db) = temp_db();
        let first = add_file(&db, dir.path(), "first.txt");
        db.write(|tx| {
            tx.execute("DELETE FROM files WHERE id = ?1", [first])?;
            Ok(())
        })
        .unwrap();
        let second = add_file(&db, dir.path(), "second.txt");
        assert!(second > first);
    }

    #[test]
    fn reader_cannot_write_and_reads_during_a_write() {
        let (dir, db) = temp_db();
        let reader = db.reader().unwrap();
        assert!(
            reader
                .execute("INSERT INTO settings (key, value) VALUES ('x', 'y')", [])
                .is_err()
        );
        db.write(|tx| {
            tx.execute("INSERT INTO settings (key, value) VALUES ('a', '1')", [])?;
            // While the write is open, a reader still sees the committed state.
            let other = db.reader()?;
            let n: i64 = other.query_row("SELECT count(*) FROM settings", [], |row| row.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
        drop(db);
        drop(dir);
    }
}
