//! Text found in pictures. It is kept in `sections`, like the text of any file, so keyword
//! and meaning search need no change. Each picture has one row: its contents were read with
//! this engine key, even if no text was found. The OCR itself runs in the engine. See
//! "Text in pictures" in `docs/ENGINE.md`.
//!
//! The content hash of `files` belongs to the photo job, so this module never reads or
//! writes it.

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::embed;
use crate::error::{Error, Result};
use crate::jobs::{self, JobKind};
use crate::photos;
use crate::scanned;
use crate::settings;
use crate::text::Section;

/// Priority of image text jobs: below text (0), photos (-1) and meaning (-2).
pub const JOB_PRIORITY: i64 = -3;

/// The engine key of the reader that last filled the pictures. A new key retries the
/// pictures whose jobs failed.
const ENGINE_KEY: &str = "image_text_engine";

/// Stores the text read from a picture, and the hash of the contents it was read from.
/// Replaces the old sections, and queues an embed job if there is text.
pub fn store(
    tx: &Transaction<'_>,
    file_id: i64,
    engine: &str,
    hash: &[u8],
    sections: &[Section],
) -> Result<()> {
    tx.execute("DELETE FROM sections WHERE file_id = ?1", [file_id])?;
    // The passages were cut from the old sections, so the picture must be embedded again.
    embed::forget(tx, file_id)?;
    if !sections.is_empty() {
        jobs::enqueue(tx, file_id, JobKind::Embed, embed::JOB_PRIORITY)?;
    }
    for (ord, section) in sections.iter().enumerate() {
        tx.execute(
            "INSERT INTO sections (file_id, ord, start_line, page, heading, text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                file_id,
                i64::try_from(ord).unwrap_or(i64::MAX),
                section.start_line,
                section.page,
                section.heading,
                section.text
            ],
        )?;
    }
    tx.execute(
        "INSERT INTO image_text (file_id, engine, hash) VALUES (?1, ?2, ?3) \
         ON CONFLICT(file_id) DO UPDATE SET engine = excluded.engine, hash = excluded.hash",
        params![file_id, engine, hash],
    )?;
    Ok(())
}

/// Removes the text read from a picture, its embed state and its row. The job is left alone.
pub fn clear(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    tx.execute("DELETE FROM sections WHERE file_id = ?1", [file_id])?;
    embed::forget(tx, file_id)?;
    tx.execute("DELETE FROM image_text WHERE file_id = ?1", [file_id])?;
    Ok(())
}

/// Removes only the row of a picture, so the picture is read again the next time it is
/// asked for, and keeps its text until then. Used when the contents are not known, such as
/// when the file cannot be read.
pub fn forget_row(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    tx.execute("DELETE FROM image_text WHERE file_id = ?1", [file_id])?;
    Ok(())
}

/// Removes everything picture text left behind, including its queued job. Used when a file
/// stops being a picture.
pub fn clear_all(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    clear(tx, file_id)?;
    tx.execute(
        "DELETE FROM jobs WHERE file_id = ?1 AND kind = ?2",
        (file_id, JobKind::ImageText.as_str()),
    )?;
    Ok(())
}

/// True if the picture's contents (`hash`) were already read with this engine key.
pub fn is_done(conn: &Connection, file_id: i64, engine: &str, hash: &[u8]) -> Result<bool> {
    let done: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM image_text \
           WHERE file_id = ?1 AND engine = ?2 AND hash = ?3)",
        params![file_id, engine, hash],
        |row| row.get(0),
    )?;
    Ok(done)
}

/// True if the folder that holds this file has text in its pictures switched on.
pub fn wanted_for_file(conn: &Connection, file_id: i64) -> Result<bool> {
    let on: Option<bool> = conn
        .query_row(
            "SELECT d.read_images FROM files f JOIN folders d ON d.id = f.folder_id \
             WHERE f.id = ?1",
            [file_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(on.unwrap_or(false))
}

/// Queues the pictures that need their text read with this engine key. A picture with a
/// job in any state is left alone, so a failed one is not retried at every start. When the
/// engine key differs from the last one, failed jobs are queued again. `folder` limits the
/// search to one folder. Returns how many were queued.
pub fn enqueue_missing(tx: &Transaction<'_>, engine: &str, folder: Option<i64>) -> Result<u64> {
    retry_failed_for_new_engine(tx, engine)?;
    let found: Vec<(i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT f.id, f.name FROM files f JOIN folders d ON d.id = f.folder_id \
             WHERE f.kind = 'image' AND d.read_images = 1 AND (?2 IS NULL OR d.id = ?2) \
               AND NOT EXISTS (SELECT 1 FROM image_text t \
                 WHERE t.file_id = f.id AND t.engine = ?1) \
               AND NOT EXISTS (SELECT 1 FROM jobs j \
                 WHERE j.file_id = f.id AND j.kind = 'image_text')",
        )?;
        let rows = stmt.query_map(params![engine, folder], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut queued = 0;
    for (id, name) in &found {
        if photos::is_candidate(name) {
            jobs::enqueue(tx, *id, JobKind::ImageText, JOB_PRIORITY)?;
            queued += 1;
        }
    }
    Ok(queued)
}

/// Queues again the picture jobs that failed, once, when the reader's key has changed.
fn retry_failed_for_new_engine(tx: &Transaction<'_>, engine: &str) -> Result<()> {
    if settings::get(tx, ENGINE_KEY)?.as_deref() == Some(engine) {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM jobs WHERE kind = ?1 AND state = 'failed'",
        [JobKind::ImageText.as_str()],
    )?;
    settings::set(tx, ENGINE_KEY, engine)
}

/// Switches text in the pictures of a folder on or off. On queues the missing pictures.
/// Off removes the text, rows, embed state and jobs of its pictures in the same step, so
/// that a job which finishes later finds no job and drops its result. Setting the value it
/// already has does nothing.
pub fn set_folder(tx: &Transaction<'_>, folder_id: i64, on: bool, engine: &str) -> Result<()> {
    let current: Option<bool> = tx
        .query_row(
            "SELECT read_images FROM folders WHERE id = ?1",
            [folder_id],
            |row| row.get(0),
        )
        .optional()?;
    let current = current.ok_or_else(|| Error::NotFound(format!("folder {folder_id}")))?;
    if current == on {
        return Ok(());
    }
    tx.execute(
        "UPDATE folders SET read_images = ?2 WHERE id = ?1",
        params![folder_id, on],
    )?;
    if on {
        enqueue_missing(tx, engine, Some(folder_id))?;
        // The scanned pages of PDFs are read by the same reader.
        scanned::enqueue_missing(tx, engine, Some(folder_id))?;
        return Ok(());
    }
    scanned::clear_folder(tx, folder_id)?;
    let ids: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT file_id FROM image_text WHERE file_id IN \
               (SELECT id FROM files WHERE folder_id = ?1) \
             UNION \
             SELECT file_id FROM jobs WHERE kind = ?2 AND file_id IN \
               (SELECT id FROM files WHERE folder_id = ?1)",
        )?;
        let rows = stmt.query_map(params![folder_id, JobKind::ImageText.as_str()], |row| {
            row.get(0)
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in ids {
        clear_all(tx, id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::db::test_support::temp_db;
    use crate::text::document_sections;

    /// Adds a folder with a picture in it, and returns (folder id, picture id).
    fn setup(db: &Database, name: &str) -> (i64, i64) {
        db.write(|tx| {
            tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
            let folder = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, ?2, ?3, 'image', 1, 1)",
                params![folder, format!("/f/{name}"), name],
            )?;
            Ok((folder, tx.last_insert_rowid()))
        })
        .unwrap()
    }

    fn count(db: &Database, sql: &str) -> i64 {
        db.reader()
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn switching_on_queues_pictures_and_off_removes_their_text() {
        let (_dir, db) = temp_db();
        let (folder, pic) = setup(&db, "pic.png");
        db.write(|tx| set_folder(tx, folder, true, "e1")).unwrap();
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'image_text'"),
            1
        );

        let sections = document_sections(None, None, "quarterly report");
        db.write(|tx| store(tx, pic, "e1", &[7], &sections))
            .unwrap();
        assert_eq!(count(&db, "SELECT count(*) FROM sections"), 1);
        assert_eq!(count(&db, "SELECT count(*) FROM embedded_files"), 0);
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'embed'"),
            1
        );

        // Setting the same value again changes nothing.
        db.write(|tx| set_folder(tx, folder, true, "e1")).unwrap();
        assert_eq!(count(&db, "SELECT count(*) FROM image_text"), 1);

        db.write(|tx| set_folder(tx, folder, false, "e1")).unwrap();
        assert_eq!(count(&db, "SELECT count(*) FROM sections"), 0);
        assert_eq!(count(&db, "SELECT count(*) FROM image_text"), 0);
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM jobs WHERE kind IN ('embed', 'image_text')"
            ),
            0
        );
        assert_eq!(
            count(&db, "SELECT count(*) FROM folders WHERE read_images = 0"),
            1
        );
    }

    #[test]
    fn a_picture_with_a_row_or_a_job_is_not_queued_again() {
        let (_dir, db) = temp_db();
        let (folder, pic) = setup(&db, "pic.jpg");
        db.write(|tx| set_folder(tx, folder, true, "e1")).unwrap();
        // The job is queued already, so starting again queues nothing.
        assert_eq!(db.write(|tx| enqueue_missing(tx, "e1", None)).unwrap(), 0);
        db.write(|tx| {
            tx.execute("DELETE FROM jobs WHERE kind = 'image_text'", [])?;
            store(tx, pic, "e1", &[1], &[])
        })
        .unwrap();
        assert_eq!(db.write(|tx| enqueue_missing(tx, "e1", None)).unwrap(), 0);
        // A new reader key reads the picture again.
        assert_eq!(db.write(|tx| enqueue_missing(tx, "e2", None)).unwrap(), 1);
    }

    #[test]
    fn failed_pictures_wait_for_a_new_reader_key() {
        let (_dir, db) = temp_db();
        let (folder, _pic) = setup(&db, "bad.png");
        db.write(|tx| set_folder(tx, folder, true, "e1")).unwrap();
        db.write(|tx| {
            tx.execute(
                "UPDATE jobs SET state = 'failed' WHERE kind = 'image_text'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        // A restart with the same key does not retry it.
        assert_eq!(db.write(|tx| enqueue_missing(tx, "e1", None)).unwrap(), 0);
        // A new key does.
        assert_eq!(db.write(|tx| enqueue_missing(tx, "e2", None)).unwrap(), 1);
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE state = 'failed'"),
            0
        );
    }

    #[test]
    fn a_folder_that_is_not_there_is_not_found() {
        let (_dir, db) = temp_db();
        assert!(matches!(
            db.write(|tx| set_folder(tx, 99, true, "e1")),
            Err(Error::NotFound(_))
        ));
    }
}
