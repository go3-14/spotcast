use std::str::FromStr;

use rusqlite::Transaction;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobKind {
    Text,
    Image,
    /// Text of a PDF. A kind of its own, because it needs a library that may be missing.
    Pdf,
    /// Vectors of the passages of a document, for meaning search. Waits for its model.
    Embed,
    /// Text read from a picture by OCR. Waits for its reader, which may be missing.
    ImageText,
    /// Text read from one scanned page of a PDF by OCR. Waits for the PDF library and the
    /// reader, which may be missing.
    ScannedPdf,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::Text => "text",
            JobKind::Image => "image",
            JobKind::Pdf => "pdf",
            JobKind::Embed => "embed",
            JobKind::ImageText => "image_text",
            JobKind::ScannedPdf => "scanned_pdf",
        }
    }
}

impl FromStr for JobKind {
    type Err = Error;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match s {
            "text" => JobKind::Text,
            "image" => JobKind::Image,
            "pdf" => JobKind::Pdf,
            "embed" => JobKind::Embed,
            "image_text" => JobKind::ImageText,
            "scanned_pdf" => JobKind::ScannedPdf,
            _ => return Err(Error::invalid("unknown job kind")),
        })
    }
}

/// Taken off the priority of the jobs of a chosen folder that cannot be reached. The
/// claim reads jobs in order of priority and stops above `PARKED_BELOW`, so these cost it
/// nothing however many there are.
const PARKED: i64 = 1_000_000;
pub(crate) const PARKED_BELOW: i64 = -PARKED / 2;

/// The `last_error` of a job whose file is not at its path, after one, two and more looks.
pub(crate) const MISSING_ONCE: &str = "missing";
pub(crate) const MISSING_TWICE: &str = "missing twice";
pub(crate) const MISSING_LONG: &str = "missing for long";

/// Sets the jobs of a folder aside, or puts them back and looks for missing files again
/// without any wait.
pub(crate) fn park(tx: &Transaction<'_>, folder_id: i64, parked: bool) -> Result<()> {
    let sql = if parked {
        format!(
            "UPDATE jobs SET priority = priority - {PARKED} WHERE priority > {PARKED_BELOW} \
             AND file_id IN (SELECT id FROM files WHERE folder_id = ?1)"
        )
    } else {
        format!(
            "UPDATE jobs SET priority = priority + {PARKED}, \
             not_before = CASE WHEN last_error LIKE 'missing%' THEN 0 ELSE not_before END \
             WHERE priority <= {PARKED_BELOW} \
             AND file_id IN (SELECT id FROM files WHERE folder_id = ?1)"
        )
    };
    tx.execute(&sql, [folder_id])?;
    Ok(())
}

/// Queues a job for a file, or queues it again if one already exists. A repeat
/// raises the generation so that work already running is dropped when it finishes.
pub fn enqueue(tx: &Transaction<'_>, file_id: i64, kind: JobKind, priority: i64) -> Result<()> {
    let mut stmt = tx.prepare_cached(
        "INSERT INTO jobs (file_id, kind, priority) VALUES (?1, ?2, ?3 - ?4 * EXISTS( \
           SELECT 1 FROM files f JOIN folders d ON d.id = f.folder_id \
           WHERE f.id = ?1 AND d.state IN ('unavailable', 'emptied'))) \
         ON CONFLICT(file_id, kind) DO UPDATE SET \
           state = 'queued', attempts = 0, not_before = 0, last_error = NULL, \
           priority = excluded.priority, generation = generation + 1",
    )?;
    stmt.execute((file_id, kind.as_str(), priority, PARKED))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    #[test]
    fn enqueue_twice_leaves_one_row_and_resets_it() {
        let (dir, db) = temp_db();
        db.write(|tx| {
            tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
            let folder_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, '/f/a.txt', 'a.txt', 'text', 1, 1)",
                [folder_id],
            )?;
            Ok(())
        })
        .unwrap();
        db.write(|tx| enqueue(tx, 1, JobKind::Text, 0)).unwrap();
        db.write(|tx| {
            tx.execute(
                "UPDATE jobs SET state = 'failed', attempts = 3, last_error = 'boom', not_before = 99",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        db.write(|tx| enqueue(tx, 1, JobKind::Text, 5)).unwrap();

        let conn = db.reader().unwrap();
        let (count, state, attempts, generation, priority, last_error, not_before): (
            i64,
            String,
            i64,
            i64,
            i64,
            Option<String>,
            i64,
        ) = conn
            .query_row(
                "SELECT count(*), state, attempts, generation, priority, last_error, not_before \
                 FROM jobs",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(state, "queued");
        assert_eq!(attempts, 0);
        assert_eq!(generation, 2);
        assert_eq!(priority, 5);
        assert_eq!(last_error, None);
        assert_eq!(not_before, 0);
        drop(conn);
        drop(db);
        drop(dir);
    }

    #[test]
    fn kind_names_round_trip() {
        for kind in [
            JobKind::Text,
            JobKind::Image,
            JobKind::Pdf,
            JobKind::Embed,
            JobKind::ImageText,
            JobKind::ScannedPdf,
        ] {
            assert_eq!(kind.as_str().parse::<JobKind>().unwrap(), kind);
        }
        assert!("video".parse::<JobKind>().is_err());
    }
}
