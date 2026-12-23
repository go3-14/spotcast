use std::path::Path;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, Transaction};

use crate::error::{Error, Result};
use crate::policy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderState {
    New,
    Ready,
    /// Cannot be read, perhaps because it is unplugged.
    Unavailable,
    /// Reads as empty although it held files before.
    Emptied,
}

impl FolderState {
    pub fn as_str(self) -> &'static str {
        match self {
            FolderState::New => "new",
            FolderState::Ready => "ready",
            FolderState::Unavailable => "unavailable",
            FolderState::Emptied => "emptied",
        }
    }
}

impl FromStr for FolderState {
    type Err = Error;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match s {
            "new" => FolderState::New,
            "ready" => FolderState::Ready,
            "unavailable" => FolderState::Unavailable,
            "emptied" => FolderState::Emptied,
            _ => return Err(Error::invalid("unknown folder state")),
        })
    }
}

impl FromSql for FolderState {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value
            .as_str()?
            .parse()
            .map_err(|_| FromSqlError::InvalidType)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub path: String,
    /// Unix seconds.
    pub added_at: i64,
    pub state: FolderState,
    /// Text in the pictures of this folder is read. Off unless the user switched it on.
    pub read_images: bool,
}

/// Adds a folder by its real path. It must be an existing directory that does not
/// overlap a folder already added.
pub fn add(tx: &Transaction<'_>, path: &Path) -> Result<Folder> {
    let canonical = path
        .canonicalize()
        .map_err(|_| Error::invalid("not an existing folder"))?;
    if !canonical.is_dir() {
        return Err(Error::invalid("not a folder"));
    }
    let text = canonical
        .to_str()
        .ok_or_else(|| Error::invalid("the folder path is not valid Unicode"))?;
    let stored = plain_path(text).to_string();
    let new = Path::new(&stored);
    if policy::is_sensitive_path(new) {
        return Err(Error::invalid(
            "this folder holds keys or browser data, so Spotcast will not index it",
        ));
    }

    let mut stmt = tx.prepare_cached("SELECT path FROM folders")?;
    let existing: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    // Compare by components, so "/a/bc" is not inside "/a/b".
    for other in existing {
        let old = Path::new(&other);
        if new.starts_with(old) || old.starts_with(new) {
            return Err(Error::FolderOverlap {
                path: stored,
                existing: other,
            });
        }
    }

    let added_at = unix_now();
    tx.execute(
        "INSERT INTO folders (path, added_at) VALUES (?1, ?2)",
        (&stored, added_at),
    )?;
    Ok(Folder {
        id: tx.last_insert_rowid(),
        path: stored,
        added_at,
        state: FolderState::New,
        read_images: false,
    })
}

pub fn list(conn: &Connection) -> Result<Vec<Folder>> {
    let mut stmt = conn
        .prepare_cached("SELECT id, path, added_at, state, read_images FROM folders ORDER BY id")?;
    let folders = stmt
        .query_map([], |row| {
            Ok(Folder {
                id: row.get(0)?,
                path: row.get(1)?,
                added_at: row.get(2)?,
                state: row.get(3)?,
                read_images: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(folders)
}

/// Removes a folder and everything below it, including its keyword index entries.
/// Returns the ids of the files that were removed.
pub fn remove(tx: &Transaction<'_>, id: i64) -> Result<Vec<i64>> {
    let file_ids: Vec<i64> = {
        let mut stmt = tx.prepare_cached("SELECT id FROM files WHERE folder_id = ?1")?;
        stmt.query_map([id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let deleted = tx.execute("DELETE FROM folders WHERE id = ?1", [id])?;
    if deleted == 0 {
        return Err(Error::NotFound(format!("folder {id}")));
    }
    Ok(file_ids)
}

/// Sets the state. Writes only when it differs. Returns whether it changed.
pub fn set_state(tx: &Transaction<'_>, id: i64, state: FolderState) -> Result<bool> {
    let changed = tx.execute(
        "UPDATE folders SET state = ?2 WHERE id = ?1 AND state != ?2",
        (id, state.as_str()),
    )?;
    if changed > 0 {
        let parked = matches!(state, FolderState::Unavailable | FolderState::Emptied);
        crate::jobs::park(tx, id, parked)?;
    }
    Ok(changed > 0)
}

/// Removes the `\\?\` prefix Windows adds to canonical paths. UNC paths keep it.
fn plain_path(path: &str) -> &str {
    match path.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with(r"UNC\") && rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => path,
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;
    use std::fs;

    #[test]
    fn strips_verbatim_prefix_for_drive_paths_only() {
        assert_eq!(plain_path(r"\\?\C:\Users\x"), r"C:\Users\x");
        assert_eq!(plain_path(r"\\?\UNC\server\share"), r"\\?\UNC\server\share");
        assert_eq!(plain_path(r"C:\plain"), r"C:\plain");
        assert_eq!(plain_path("/unix/path"), "/unix/path");
    }

    #[test]
    fn overlap_rules_compare_components() {
        let (dir, db) = temp_db();
        let root = dir.path().join("root");
        for sub in ["a/b", "a/bc", "a/b/c", "c"] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        fs::write(root.join("file.txt"), b"x").unwrap();
        let add_path = |p: &Path| db.write(|tx| add(tx, p));

        add_path(&root.join("a/b")).unwrap();
        // Not inside "a/b", even though the text starts the same way.
        add_path(&root.join("a/bc")).unwrap();
        assert!(matches!(
            add_path(&root.join("a/b/c")),
            Err(Error::FolderOverlap { .. })
        ));
        assert!(matches!(
            add_path(&root.join("a/b")),
            Err(Error::FolderOverlap { .. })
        ));
        // Reaches the same folder through "..".
        assert!(matches!(
            add_path(&root.join("a/b/c/../../b")),
            Err(Error::FolderOverlap { .. })
        ));
        // Contains "a/b" and "a/bc".
        assert!(matches!(
            add_path(&root.join("a")),
            Err(Error::FolderOverlap { .. })
        ));
        assert!(matches!(
            add_path(&root.join("file.txt")),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            add_path(&root.join("missing")),
            Err(Error::Invalid(_))
        ));
        add_path(&root.join("c")).unwrap();
        assert_eq!(list(&db.reader().unwrap()).unwrap().len(), 3);
    }

    #[test]
    fn set_state_writes_only_on_change() {
        let (dir, db) = temp_db();
        let folder = db.write(|tx| add(tx, dir.path())).unwrap();
        assert!(
            db.write(|tx| set_state(tx, folder.id, FolderState::Ready))
                .unwrap()
        );
        assert!(
            !db.write(|tx| set_state(tx, folder.id, FolderState::Ready))
                .unwrap()
        );
        let listed = list(&db.reader().unwrap()).unwrap();
        assert_eq!(listed[0].state, FolderState::Ready);
    }

    #[test]
    fn remove_clears_files_and_keyword_index() {
        let (dir, db) = temp_db();
        let folder = db.write(|tx| add(tx, dir.path())).unwrap();
        let file_id = db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (?1, '/x/a.txt', 'a.txt', 'text', 1, 1)",
                    [folder.id],
                )?;
                let file_id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO sections (file_id, ord, text) VALUES (?1, 0, 'hello world')",
                    [file_id],
                )?;
                Ok(file_id)
            })
            .unwrap();
        let removed = db.write(|tx| remove(tx, folder.id)).unwrap();
        assert_eq!(removed, vec![file_id]);
        let sections: i64 = db
            .reader()
            .unwrap()
            .query_row("SELECT count(*) FROM sections", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sections, 0);
        db.write(|tx| {
            tx.execute(
                "INSERT INTO sections_fts(sections_fts, rank) VALUES('integrity-check', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(matches!(
            db.write(|tx| remove(tx, folder.id)),
            Err(Error::NotFound(_))
        ));
    }
}
