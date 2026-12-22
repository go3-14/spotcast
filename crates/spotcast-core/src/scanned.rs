//! Text of scanned PDF pages, read by OCR one page per job. The pages of a PDF that have
//! almost no text are listed in `scanned_pages`; each page is marked with the key of the
//! reader that read it, so a restart goes on from the first page not yet read. The OCR text
//! is kept in `sections` with `ocr = 1`, so the text the PDF has itself is never touched.
//! See "Scanned pages" in `docs/ENGINE.md`.

use rusqlite::{Connection, Transaction, params};

use crate::embed;
use crate::error::Result;
use crate::image_text;
use crate::jobs::{self, JobKind};
use crate::settings;
use crate::text::Section;

/// Priority of scanned page jobs: below everything else, so text and pictures come first.
pub const JOB_PRIORITY: i64 = -4;

/// The engine key of the reader that last filled the scanned pages. A new key retries the
/// files whose jobs failed.
const ENGINE_KEY: &str = "scanned_pdf_engine";

/// The lowest page that has not been read with this reader key, if any.
pub fn next_page(conn: &Connection, file_id: i64, key: &str) -> Result<Option<u32>> {
    let mut stmt = conn.prepare_cached(
        "SELECT page FROM scanned_pages WHERE file_id = ?1 AND (engine IS NULL OR engine <> ?2) \
         ORDER BY page LIMIT 1",
    )?;
    let mut rows = stmt.query(params![file_id, key])?;
    match rows.next()? {
        Some(row) => Ok(Some(row.get(0)?)),
        None => Ok(None),
    }
}

/// Saves the OCR text of one page, and marks the page as read with `key`, in the caller's
/// transaction. Text read before for the same page is replaced. A page with no text gets
/// an empty `sections`, and is still marked. The PDF's own text is not changed.
pub fn store_page(
    tx: &Transaction<'_>,
    file_id: i64,
    page: u32,
    key: &str,
    sections: &[Section],
) -> Result<()> {
    tx.execute(
        "DELETE FROM sections WHERE file_id = ?1 AND ocr = 1 AND page = ?2",
        params![file_id, page],
    )?;
    for section in sections {
        // The order number goes after the last section of the file, because the order
        // numbers of the PDF's own text are already taken.
        tx.execute(
            "INSERT INTO sections (file_id, ord, start_line, page, heading, text, ocr) \
             VALUES (?1, (SELECT coalesce(max(ord), -1) + 1 FROM sections WHERE file_id = ?1), \
                     NULL, ?2, NULL, ?3, 1)",
            params![file_id, page, section.text],
        )?;
    }
    tx.execute(
        "UPDATE scanned_pages SET engine = ?3 WHERE file_id = ?1 AND page = ?2",
        params![file_id, page, key],
    )?;
    Ok(())
}

/// Called when all pages are read. The OCR text has no passages yet, so the file is cut and
/// embedded again, once. Nothing happens if there is no OCR text without passages.
pub fn finish(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    let missing: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sections s WHERE s.file_id = ?1 AND s.ocr = 1 \
           AND NOT EXISTS (SELECT 1 FROM passages p WHERE p.section_id = s.id))",
        [file_id],
        |row| row.get(0),
    )?;
    if missing {
        embed::forget(tx, file_id)?;
        jobs::enqueue(tx, file_id, JobKind::Embed, embed::JOB_PRIORITY)?;
    }
    Ok(())
}

/// Queues the scanned pages of a PDF that was just read, when its folder has text in its
/// pictures switched on. A job that was running for the old contents is removed, so that it
/// finds no job and drops its result. Call it after the pages were stored, which marks every
/// page as not read.
pub fn queue_after_read(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM jobs WHERE file_id = ?1 AND kind = ?2",
        (file_id, JobKind::ScannedPdf.as_str()),
    )?;
    requeue_unread(tx, file_id)
}

/// Queues a PDF's scanned pages that were never read, when its folder has the switch on and
/// no scanned page job exists in any state. Used when a PDF is read, when it is moved, and when
/// its contents are unchanged, so that a job which stopped for a change in the time does not
/// leave its pages unread. Pages already read are never read again.
pub fn requeue_unread(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    let unread: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM scanned_pages WHERE file_id = ?1 AND engine IS NULL)",
        [file_id],
        |row| row.get(0),
    )?;
    let has_job: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE file_id = ?1 AND kind = ?2)",
        (file_id, JobKind::ScannedPdf.as_str()),
        |row| row.get(0),
    )?;
    if unread && !has_job && image_text::wanted_for_file(tx, file_id)? {
        jobs::enqueue(tx, file_id, JobKind::ScannedPdf, JOB_PRIORITY)?;
    }
    Ok(())
}

/// Queues the PDFs that have pages not read with this key. A file with a job in any state
/// is left alone, so a failed one is not retried at every start. When the key differs from
/// the last one, failed jobs are queued again, once. `folder` limits the search to one
/// folder. Returns how many were queued.
pub fn enqueue_missing(tx: &Transaction<'_>, key: &str, folder: Option<i64>) -> Result<u64> {
    retry_failed_for_new_engine(tx, key)?;
    let found: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT f.id FROM files f JOIN folders d ON d.id = f.folder_id \
             WHERE f.kind = 'pdf' AND d.read_images = 1 AND (?2 IS NULL OR d.id = ?2) \
               AND EXISTS (SELECT 1 FROM scanned_pages p \
                 WHERE p.file_id = f.id AND (p.engine IS NULL OR p.engine <> ?1)) \
               AND NOT EXISTS (SELECT 1 FROM jobs j \
                 WHERE j.file_id = f.id AND j.kind = 'scanned_pdf')",
        )?;
        let rows = stmt.query_map(params![key, folder], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in &found {
        jobs::enqueue(tx, *id, JobKind::ScannedPdf, JOB_PRIORITY)?;
    }
    Ok(found.len() as u64)
}

/// Queues again the scanned page jobs that failed, once, when the reader's key has changed.
fn retry_failed_for_new_engine(tx: &Transaction<'_>, key: &str) -> Result<()> {
    if settings::get(tx, ENGINE_KEY)?.as_deref() == Some(key) {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM jobs WHERE kind = ?1 AND state = 'failed'",
        [JobKind::ScannedPdf.as_str()],
    )?;
    settings::set(tx, ENGINE_KEY, key)
}

/// Removes the OCR text of a PDF, the marks of its pages, its embed state and its job, in
/// the caller's transaction. The pages are listed again when the switch goes back on. The
/// PDF's own text stays, and is embedded again if there is any.
pub fn clear_file(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    let removed = tx.execute(
        "DELETE FROM sections WHERE file_id = ?1 AND ocr = 1",
        [file_id],
    )?;
    tx.execute(
        "UPDATE scanned_pages SET engine = NULL WHERE file_id = ?1",
        [file_id],
    )?;
    tx.execute(
        "DELETE FROM jobs WHERE file_id = ?1 AND kind = ?2",
        (file_id, JobKind::ScannedPdf.as_str()),
    )?;
    // Only a file that had OCR text changes what it is embedded from. Others are left alone.
    if removed > 0 {
        embed::forget(tx, file_id)?;
        let has_text: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM sections WHERE file_id = ?1)",
            [file_id],
            |row| row.get(0),
        )?;
        if has_text {
            jobs::enqueue(tx, file_id, JobKind::Embed, embed::JOB_PRIORITY)?;
        }
    }
    Ok(())
}

/// Calls `clear_file` for each PDF of a folder that has scanned pages. Used when text in
/// pictures is switched off for the folder.
pub fn clear_folder(tx: &Transaction<'_>, folder_id: i64) -> Result<()> {
    let ids: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT p.file_id FROM scanned_pages p JOIN files f ON f.id = p.file_id \
             WHERE f.folder_id = ?1",
        )?;
        let rows = stmt.query_map([folder_id], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in ids {
        clear_file(tx, id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::db::test_support::temp_db;
    use crate::documents;
    use crate::text::document_sections;

    const KEY: &str = "ppocrv6-small/v1";

    /// A folder with reading on and a PDF whose pages 2 and 4 are scanned, plus its pages.
    fn setup(db: &Database) -> i64 {
        db.write(|tx| {
            tx.execute(
                "INSERT INTO folders (path, added_at, read_images) VALUES ('/f', 0, 1)",
                [],
            )?;
            let folder = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns, content_hash) \
                 VALUES (?1, '/f/scan.pdf', 'scan.pdf', 'pdf', 9, 1, x'01')",
                [folder],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO sections (file_id, ord, page, text) VALUES (?1, 0, 1, 'native words')",
                [id],
            )?;
            documents::store_scanned_pages(tx, id, &[2, 4])?;
            queue_after_read(tx, id)?;
            Ok(id)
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
    fn pages_are_read_in_order_and_each_is_marked() {
        let (_dir, db) = temp_db();
        let id = setup(&db);
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
            1
        );
        assert_eq!(
            db.reader()
                .map(|c| next_page(&c, id, KEY).unwrap())
                .unwrap(),
            Some(2)
        );
        let sections = document_sections(Some(2), None, "page two words");
        db.write(|tx| store_page(tx, id, 2, KEY, &sections))
            .unwrap();
        assert_eq!(
            db.reader()
                .map(|c| next_page(&c, id, KEY).unwrap())
                .unwrap(),
            Some(4)
        );
        db.write(|tx| store_page(tx, id, 4, KEY, &[])).unwrap();
        assert_eq!(
            db.reader()
                .map(|c| next_page(&c, id, KEY).unwrap())
                .unwrap(),
            None
        );
        // The PDF's own section is still there, and the OCR one is marked.
        assert_eq!(count(&db, "SELECT count(*) FROM sections WHERE ocr = 0"), 1);
        let pages: String = db
            .reader()
            .unwrap()
            .query_row(
                "SELECT group_concat(page) FROM (SELECT page FROM sections WHERE ocr = 1 ORDER BY ord)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            pages, "2",
            "the OCR text keeps its page number; a page with no text has none"
        );
    }

    #[test]
    fn storing_a_page_again_replaces_only_its_own_ocr_text() {
        let (_dir, db) = temp_db();
        let id = setup(&db);
        db.write(|tx| store_page(tx, id, 2, KEY, &document_sections(Some(2), None, "first")))
            .unwrap();
        db.write(|tx| store_page(tx, id, 4, KEY, &document_sections(Some(4), None, "four")))
            .unwrap();
        db.write(|tx| store_page(tx, id, 2, KEY, &document_sections(Some(2), None, "second")))
            .unwrap();
        let texts: String = db
            .reader()
            .unwrap()
            .query_row(
                "SELECT group_concat(text, '|') FROM (SELECT text FROM sections ORDER BY ord)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(texts, "native words|four|second");
        // Every order number is used once.
        assert_eq!(count(&db, "SELECT count(DISTINCT ord) FROM sections"), 3);
    }

    #[test]
    fn switching_off_keeps_native_text_and_resets_the_marks() {
        let (_dir, db) = temp_db();
        let id = setup(&db);
        db.write(|tx| {
            store_page(
                tx,
                id,
                2,
                KEY,
                &document_sections(Some(2), None, "ocr text"),
            )
        })
        .unwrap();
        db.write(|tx| finish(tx, id)).unwrap();
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'embed'"),
            1
        );
        db.write(|tx| clear_folder(tx, 1)).unwrap();
        assert_eq!(count(&db, "SELECT count(*) FROM sections WHERE ocr = 1"), 0);
        assert_eq!(count(&db, "SELECT count(*) FROM sections"), 1);
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM scanned_pages WHERE engine IS NULL"
            ),
            2
        );
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
            0
        );
        // The native text is embedded again, since its passages were forgotten.
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'embed'"),
            1
        );
        assert_eq!(count(&db, "SELECT count(*) FROM embedded_files"), 0);
    }

    #[test]
    fn finishing_queues_one_embed_job_and_only_once() {
        let (_dir, db) = temp_db();
        let id = setup(&db);
        db.write(|tx| store_page(tx, id, 2, KEY, &document_sections(Some(2), None, "ocr")))
            .unwrap();
        db.write(|tx| finish(tx, id)).unwrap();
        db.write(|tx| finish(tx, id)).unwrap();
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'embed'"),
            1
        );
    }

    #[test]
    fn a_new_key_queues_the_pages_again_and_a_restart_does_not_queue_a_failed_job() {
        let (_dir, db) = temp_db();
        setup(&db);
        db.write(|tx| {
            tx.execute("DELETE FROM jobs WHERE kind = 'scanned_pdf'", [])?;
            tx.execute("UPDATE scanned_pages SET engine = ?1 WHERE page = 2", [KEY])?;
            tx.execute("UPDATE scanned_pages SET engine = ?1 WHERE page = 4", [KEY])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.write(|tx| enqueue_missing(tx, KEY, None)).unwrap(), 0);
        assert_eq!(
            db.write(|tx| enqueue_missing(tx, "other/v2", None))
                .unwrap(),
            1
        );
        db.write(|tx| {
            tx.execute(
                "UPDATE jobs SET state = 'failed' WHERE kind = 'scanned_pdf'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            db.write(|tx| enqueue_missing(tx, "other/v2", None))
                .unwrap(),
            0
        );
    }

    #[test]
    fn switching_off_a_pdf_with_nothing_read_does_not_embed_it_again() {
        let (_dir, db) = temp_db();
        setup(&db);
        db.write(|tx| clear_folder(tx, 1)).unwrap();
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'embed'"),
            0
        );
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM scanned_pages WHERE engine IS NULL"
            ),
            2
        );
    }

    #[test]
    fn requeue_unread_queues_only_unread_pages_once_and_only_with_the_switch_on() {
        let (_dir, db) = temp_db();
        let id = setup(&db);
        // The job was removed, as when the scanner saw a touched file; nothing has been read.
        db.write(|tx| {
            tx.execute("DELETE FROM jobs WHERE kind = 'scanned_pdf'", [])?;
            Ok(())
        })
        .unwrap();
        db.write(|tx| requeue_unread(tx, id)).unwrap();
        db.write(|tx| requeue_unread(tx, id)).unwrap();
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
            1
        );
        // A page read already is not what makes the job; a job in any state stops a second one.
        db.write(|tx| {
            tx.execute("DELETE FROM jobs WHERE kind = 'scanned_pdf'", [])?;
            tx.execute("UPDATE scanned_pages SET engine = ?1", [KEY])?;
            Ok(())
        })
        .unwrap();
        db.write(|tx| requeue_unread(tx, id)).unwrap();
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
            0
        );
        db.write(|tx| {
            tx.execute("UPDATE scanned_pages SET engine = NULL WHERE page = 2", [])?;
            tx.execute("UPDATE folders SET read_images = 0", [])?;
            Ok(())
        })
        .unwrap();
        db.write(|tx| requeue_unread(tx, id)).unwrap();
        assert_eq!(
            count(&db, "SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
            0
        );
    }
}
