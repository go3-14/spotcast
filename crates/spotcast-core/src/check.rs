//! Looks after the database file: the check after an unclean end, the repair of a damaged
//! one, and the two failures the rest of the engine must hear about, a damaged and a full
//! database. See "Crashes and repair" in `docs/ENGINE.md`.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rusqlite::{Connection, ErrorCode, OpenFlags, Row, Transaction};

use crate::db::{self, APPLICATION_ID, Database};
use crate::error::{Error, Result};
use crate::queue::MIN_LIMIT_MB;
use crate::user_settings::{self, Battery};
use crate::{folders, policy, settings, usage};

/// The most rows of one table that are copied out of a damaged database.
const SALVAGE_LIMIT: usize = 100_000;
/// Set in a new database when the damaged one did not give up all of the chosen folders.
const LOST_KEY: &str = "folders_lost";
/// Files SQLite keeps next to a database. The database itself comes last, so that it is the
/// last to move.
const SUFFIXES: [&str; 3] = ["-wal", "-shm", ""];

static DAMAGED: AtomicBool = AtomicBool::new(false);
static FULL: AtomicU64 = AtomicU64::new(0);

/// Called for every database error that passes through `Error`.
pub(crate) fn note(error: &rusqlite::Error) {
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            if !DAMAGED.swap(true, Ordering::SeqCst) {
                eprintln!("spotcastd: the database reports damage");
            }
        }
        Some(ErrorCode::DiskFull) => {
            FULL.fetch_add(1, Ordering::SeqCst);
        }
        _ => {}
    }
}

/// True once SQLite has reported damage, until `forget_damage`.
pub fn damage_seen() -> bool {
    DAMAGED.load(Ordering::SeqCst)
}

/// Used when the damage has been dealt with.
pub fn forget_damage() {
    DAMAGED.store(false, Ordering::SeqCst);
}

/// How many writes have failed because there was no room.
pub fn full_disks() -> u64 {
    FULL.load(Ordering::SeqCst)
}

/// True if the error says that what is stored is wrong. A full disk, a locked file or a
/// permission error is not damage.
pub fn is_damage(error: &Error) -> bool {
    use rusqlite::Error as Sql;
    let Error::Sqlite(e) = error else {
        return false;
    };
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    ) || matches!(
        e,
        Sql::Utf8Error(..)
            | Sql::FromSqlConversionFailure(..)
            | Sql::InvalidColumnType(..)
            | Sql::IntegralValueOutOfRange(..)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Sound,
    /// Only the keyword index is wrong. It can be built again from the stored text.
    KeywordIndex,
    Damaged,
}

/// SQLite's quick check, the foreign keys, and FTS5's own check against the stored text.
pub fn check(db: &Database) -> Result<Health> {
    match run_checks(db) {
        Err(e) if is_damage(&e) => Ok(Health::Damaged),
        other => other,
    }
}

fn run_checks(db: &Database) -> Result<Health> {
    let (problems, orphans) = db.write(|tx| {
        let mut stmt = tx.prepare("PRAGMA quick_check")?;
        let lines = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let orphans = tx.prepare("PRAGMA foreign_key_check")?.exists([])?;
        Ok((lines, orphans))
    })?;
    let wrong: Vec<&String> = problems.iter().filter(|line| *line != "ok").collect();
    if orphans || wrong.iter().any(|line| !line.contains("sections_fts")) {
        return Ok(Health::Damaged);
    }
    if !wrong.is_empty() {
        return Ok(Health::KeywordIndex);
    }
    let compared = db.write(|tx| {
        tx.execute(
            "INSERT INTO sections_fts(sections_fts, rank) VALUES('integrity-check', 1)",
            [],
        )?;
        Ok(())
    });
    match compared {
        Ok(()) => Ok(Health::Sound),
        Err(e) if is_damage(&e) => Ok(Health::KeywordIndex),
        Err(e) => Err(e),
    }
}

/// The database, and whether it had to be made again.
pub struct Opened {
    pub db: Database,
    pub rebuilt: bool,
    /// It was made again, and the chosen folders could not all be read from the old one.
    pub folders_lost: bool,
}

/// Opens the database. With `unclean` (the last run did not end cleanly) it is checked
/// first. A damaged one is made again; a file that is not ours or from a newer version is
/// refused as `Database::open` refuses it.
pub fn open(path: &Path, unclean: bool) -> Result<Opened> {
    let finished = finish_swap(path)?;
    let db = match Database::open(path) {
        Ok(db) => db,
        Err(e) if (is_damage(&e) || matches!(e, Error::NotSpotcast)) && is_ours(path) => {
            return rebuild(path);
        }
        Err(e) => return Err(e),
    };
    if unclean {
        let mut health = check(&db)?;
        if health == Health::KeywordIndex {
            let done = db.write(|tx| {
                tx.execute(
                    "INSERT INTO sections_fts(sections_fts) VALUES('rebuild')",
                    [],
                )?;
                Ok(())
            });
            health = match done {
                Ok(()) => check(&db)?,
                Err(e) if is_damage(&e) => Health::Damaged,
                Err(e) => return Err(e),
            };
        }
        if health != Health::Sound {
            drop(db);
            return rebuild(path);
        }
    }
    Ok(Opened {
        db,
        rebuilt: finished,
        folders_lost: false,
    })
}

/// Makes the database again, keeping the chosen folders, the settings and the usage that
/// can still be read. The new one is complete before the old one moves, so a stop at any
/// point loses nothing. The old one is left as `spotcast-damaged.db`, which
/// `drop_damaged_copy` removes.
pub fn rebuild(path: &Path) -> Result<Opened> {
    refuse_newer(path)?;
    let kept = salvage(path);
    let building = sibling(path, "new");
    remove(&building)?;
    {
        let db = Database::open(&building)?;
        db.write(|tx| restore(tx, &kept))?;
    }
    // Closing the only connection moves everything into the file itself.
    if fs::metadata(joined(&building, "-wal")).is_ok_and(|m| m.len() > 0) {
        return Err(Error::invalid("the new database could not be completed"));
    }
    // Windows flushes only a handle that may write.
    OpenOptions::new().write(true).open(&building)?.sync_all()?;
    remove(&sibling(path, "damaged"))?;
    fs::rename(&building, sibling(path, "rebuilt"))?;
    finish_swap(path)?;
    Ok(Opened {
        db: Database::open(path)?,
        rebuilt: true,
        folders_lost: kept.folders_lost,
    })
}

/// Removes the damaged file, which holds the text of the user's files and may be large.
/// It is kept, and true returned, only while folders are lost: in the run that lost them,
/// and after that as long as none is chosen. Called at every start, once the database is
/// in use, so a stop at any point cannot leave the copy behind.
pub fn drop_damaged_copy(db: &Database, path: &Path, rebuilt: bool) -> Result<bool> {
    let conn = db.reader()?;
    let lost = settings::get(&conn, LOST_KEY)?.is_some();
    if lost && (rebuilt || folders::list(&conn)?.is_empty()) {
        return Ok(true);
    }
    drop(conn);
    remove(&sibling(path, "damaged"))?;
    if lost {
        db.write(|tx| {
            tx.execute("DELETE FROM settings WHERE key = ?1", [LOST_KEY])?;
            Ok(())
        })?;
    }
    Ok(false)
}

/// Puts a finished new database in the place of the damaged one. Also run at every start,
/// in case a stop came between the steps. Returns whether there was one.
pub fn finish_swap(path: &Path) -> Result<bool> {
    let ready = sibling(path, "rebuilt");
    if !ready.try_exists()? {
        return Ok(false);
    }
    let damaged = sibling(path, "damaged");
    for suffix in SUFFIXES {
        match fs::rename(joined(path, suffix), joined(&damaged, suffix)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    fs::rename(ready, path)?;
    Ok(true)
}

/// `spotcast.db` with `tag` gives `spotcast-tag.db`.
fn sibling(path: &Path, tag: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{stem}-{tag}.db"))
}

fn joined(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    name.into()
}

/// Removes a database and its companions, if they are there.
fn remove(path: &Path) -> Result<()> {
    for suffix in SUFFIXES {
        match fs::remove_file(joined(path, suffix)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// The application id and version in the first bytes of the file, if they are SQLite's.
/// They can be older than what SQLite reads, which includes the write-ahead log.
fn header(path: &Path) -> Option<(i64, i64)> {
    let mut bytes = [0u8; 100];
    File::open(path).ok()?.read_exact(&mut bytes).ok()?;
    if !bytes.starts_with(b"SQLite format 3\0") {
        return None;
    }
    let at = |i: usize| {
        i64::from(u32::from_be_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
        ]))
    };
    Some((at(68), at(60)))
}

fn read_only(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

fn pragma(path: &Path, sql: &str) -> Option<i64> {
    let conn = read_only(path).ok()?;
    conn.query_row(sql, [], |row| row.get(0)).ok()
}

fn is_ours(path: &Path) -> bool {
    header(path).is_some_and(|(id, _)| id == APPLICATION_ID)
        || pragma(path, "PRAGMA application_id") == Some(APPLICATION_ID)
}

fn refuse_newer(path: &Path) -> Result<()> {
    let found = header(path)
        .map_or(0, |(_, version)| version)
        .max(pragma(path, "PRAGMA user_version").unwrap_or(0));
    let supported = db::supported_version();
    if found > supported {
        return Err(Error::NewerDatabase { found, supported });
    }
    Ok(())
}

#[derive(Default)]
struct Salvaged {
    /// Path, and whether text in its pictures is read.
    folders: Vec<(String, bool)>,
    /// Some or all of them could not be read.
    folders_lost: bool,
    settings: Vec<(String, String)>,
    usage: Vec<(String, String, f64, i64)>,
}

/// Reads what can still be read, each table on its own.
fn salvage(path: &Path) -> Salvaged {
    let nothing = Salvaged {
        folders_lost: true,
        ..Salvaged::default()
    };
    let Ok(conn) = read_only(path) else {
        return nothing;
    };
    // Otherwise SQLite refuses every read of a file that was cut short. Nothing can be
    // written: the connection is read-only.
    let _ = conn.pragma_update(None, "writable_schema", "ON");
    let (mut folders, mut complete) = rows(&conn, "SELECT path, read_images FROM folders", |r| {
        Ok((r.get(0)?, r.get::<_, i64>(1)? == 1))
    });
    if !complete {
        // A database from before the switch, or a damaged table: the paths have an index
        // of their own, which may still be whole.
        let (paths, all) = rows(&conn, "SELECT path FROM folders", |r| {
            Ok((r.get(0)?, false))
        });
        if all || paths.len() > folders.len() {
            (folders, complete) = (paths, all);
        }
    }
    Salvaged {
        folders,
        folders_lost: !complete,
        settings: rows(&conn, "SELECT key, value FROM settings", |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .0,
        usage: rows(&conn, "SELECT kind, key, score, used_at FROM usage", |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .0,
    }
}

/// The rows up to the first one the database cannot give, and whether that was all of
/// them. A row with a value of the wrong type is left out.
fn rows<T>(
    conn: &Connection,
    sql: &str,
    read: impl Fn(&Row<'_>) -> rusqlite::Result<T>,
) -> (Vec<T>, bool) {
    let mut out = Vec::new();
    let Ok(mut stmt) = conn.prepare(sql) else {
        return (out, false);
    };
    let Ok(mut found) = stmt.query([]) else {
        return (out, false);
    };
    while out.len() < SALVAGE_LIMIT {
        match found.next() {
            Ok(Some(row)) => out.extend(read(row).ok()),
            Ok(None) => return (out, true),
            Err(_) => break,
        }
    }
    (out, false)
}

/// Writes the salvaged values, each checked as if the user had just given it.
fn restore(tx: &Transaction<'_>, kept: &Salvaged) -> Result<()> {
    let mut chosen = Vec::new();
    for (path, read_images) in &kept.folders {
        let Some(id) = restore_folder(tx, path, &chosen)? else {
            continue;
        };
        tx.execute(
            "UPDATE folders SET read_images = ?2 WHERE id = ?1",
            (id, read_images),
        )?;
        chosen.push(path.clone());
    }
    if kept.folders_lost {
        settings::set(tx, LOST_KEY, "1")?;
    }
    for (key, value) in &kept.settings {
        let switch = matches!(value.as_str(), "0" | "1");
        let good = match key.as_str() {
            "contents" | "photos" | "indexing_paused" => switch,
            "battery" => value.parse::<Battery>().is_ok(),
            "max_index_mb" => value.parse::<u64>().is_ok_and(|mb| mb >= MIN_LIMIT_MB),
            other => other.strip_prefix("excluded:").is_some_and(|folder| {
                user_settings::check_exclusion(folder, &chosen).is_ok_and(|c| c == folder)
            }),
        };
        if good {
            settings::set(tx, key, value)?;
        }
    }
    let mut per_kind = [0usize; 2];
    for (kind, key, score, used_at) in &kept.usage {
        let Some(kind) = usage::Kind::parse(kind) else {
            continue;
        };
        let count = &mut per_kind[usize::from(kind == usage::Kind::File)];
        if key.is_empty() || !score.is_finite() || *score <= 0.0 || *used_at < 0 {
            continue;
        }
        if *count < usage::MAX_ROWS_PER_KIND {
            *count += 1;
            tx.execute(
                "INSERT OR IGNORE INTO usage (kind, key, score, used_at) VALUES (?1, ?2, ?3, ?4)",
                (kind.as_str(), key, score, used_at),
            )?;
        }
    }
    Ok(())
}

/// Adds a chosen folder again. One that cannot be seen now, such as on a drive that is
/// unplugged, is kept too, if its path is one that could have been added.
fn restore_folder(tx: &Transaction<'_>, path: &str, chosen: &[String]) -> Result<Option<i64>> {
    let at = Path::new(path);
    if at.try_exists().unwrap_or(true) {
        return match folders::add(tx, at) {
            Ok(folder) => Ok(Some(folder.id)),
            Err(Error::Invalid(_) | Error::FolderOverlap { .. }) => Ok(None),
            Err(e) => Err(e),
        };
    }
    let plain = at.is_absolute() && !path.split(['/', '\\']).any(|p| p == "." || p == "..");
    let overlaps = chosen
        .iter()
        .any(|c| at.starts_with(c) || Path::new(c).starts_with(at));
    if !plain || overlaps || policy::is_sensitive_path(at) {
        return Ok(None);
    }
    tx.execute(
        "INSERT INTO folders (path, added_at) VALUES (?1, 0)",
        [path],
    )?;
    Ok(Some(tx.last_insert_rowid()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    fn rows(db: &Database) -> Vec<(String, String)> {
        let conn = db.reader().unwrap();
        let mut stmt = conn
            .prepare("SELECT key, value FROM settings ORDER BY key")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    /// The struct is written out in full, so a new setting does not compile until it is
    /// added here, and then fails unless `restore` keeps what `save` writes for it. Give
    /// it a value that is not the default.
    #[test]
    fn a_repair_keeps_every_setting_of_the_user() {
        let (dir, db) = temp_db();
        let chosen = dir.path().canonicalize().unwrap().join("chosen");
        std::fs::create_dir_all(chosen.join("out")).unwrap();
        let chosen = chosen.to_str().unwrap().to_string();
        let settings = user_settings::UserSettings {
            contents: false,
            photos: false,
            battery: Battery::Pause,
            excluded: vec![format!("{chosen}{}out", std::path::MAIN_SEPARATOR)],
            max_index_mb: Some(500),
        };
        db.write(|tx| settings.save(tx)).unwrap();
        let written = rows(&db);
        let kept = Salvaged {
            folders: vec![(chosen, false)],
            folders_lost: false,
            settings: written.clone(),
            usage: Vec::new(),
        };
        let (_other, new) = temp_db();
        new.write(|tx| restore(tx, &kept)).unwrap();
        assert_eq!(rows(&new), written);
    }
}
