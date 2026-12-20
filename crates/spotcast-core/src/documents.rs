//! Which reader a file's text needs, and queueing the files that were never read.
//! See "Documents" in `docs/ENGINE.md`.

use rusqlite::Transaction;

use crate::error::Result;
use crate::files::FileKind;
use crate::jobs::{self, JobKind};
use crate::policy;
use crate::text::MAX_TEXT_BYTES;

/// Larger documents are found by name only. Most of a document's size is pictures.
pub const MAX_DOCUMENT_BYTES: u64 = 200 * 1024 * 1024;

/// How the text of a file is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Plain,
    Pdf,
    Docx,
    Pptx,
}

impl TextFormat {
    /// The reader for a file, or None if its text is not read. Judged by kind, size and
    /// name, without opening the file.
    pub fn of(kind: FileKind, size: u64, name: &str) -> Option<TextFormat> {
        let format = match kind {
            FileKind::Text | FileKind::Markdown | FileKind::Code => TextFormat::Plain,
            FileKind::Pdf => TextFormat::Pdf,
            FileKind::Document if has_extension(name, "docx") => TextFormat::Docx,
            FileKind::Presentation if has_extension(name, "pptx") => TextFormat::Pptx,
            _ => return None,
        };
        let most = match format {
            TextFormat::Plain => MAX_TEXT_BYTES,
            _ => MAX_DOCUMENT_BYTES,
        };
        ((1..=most).contains(&size) && policy::may_read_contents(name)).then_some(format)
    }

    /// The kind of job that reads it.
    pub fn job(self) -> JobKind {
        match self {
            TextFormat::Pdf => JobKind::Pdf,
            TextFormat::Plain | TextFormat::Docx | TextFormat::Pptx => JobKind::Text,
        }
    }
}

/// Replaces the pages of a PDF that need OCR, which the caller found by their little text.
pub fn store_scanned_pages(tx: &Transaction<'_>, file_id: i64, pages: &[u32]) -> Result<()> {
    clear_scanned_pages(tx, file_id)?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO scanned_pages (file_id, page) VALUES (?1, ?2)",
    )?;
    for page in pages {
        insert.execute((file_id, page))?;
    }
    Ok(())
}

/// Removes the list of pages that need OCR, when the text of a file is removed.
pub fn clear_scanned_pages(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    tx.execute("DELETE FROM scanned_pages WHERE file_id = ?1", [file_id])?;
    Ok(())
}

fn has_extension(name: &str, wanted: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(wanted))
}

/// Queues documents that were indexed before Spotcast could read them. A file with a job
/// in any state is left alone, so a failed one is not retried at every start. Returns how
/// many were queued.
pub fn enqueue_missing(tx: &Transaction<'_>) -> Result<u64> {
    let found: Vec<(i64, String, FileKind, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT f.id, f.name, f.kind, f.size FROM files f \
             WHERE f.kind IN ('pdf', 'document', 'presentation') AND f.content_hash IS NULL \
               AND NOT EXISTS (SELECT 1 FROM jobs j \
                 WHERE j.file_id = f.id AND j.kind IN ('text', 'pdf'))",
        )?;
        stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut queued = 0;
    for (id, name, kind, size) in found {
        if let Some(format) = TextFormat::of(kind, u64::try_from(size).unwrap_or(0), &name) {
            jobs::enqueue(tx, id, format.job(), 0)?;
            queued += 1;
        }
    }
    Ok(queued)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    #[test]
    fn formats_follow_kind_size_and_name() {
        let of = |name: &str, size| TextFormat::of(FileKind::from_name(name), size, name);
        assert_eq!(of("a.txt", 5), Some(TextFormat::Plain));
        assert_eq!(of("a.PDF", 5), Some(TextFormat::Pdf));
        assert_eq!(of("a.DocX", 5), Some(TextFormat::Docx));
        assert_eq!(of("a.pptx", 5), Some(TextFormat::Pptx));
        for unread in ["a.doc", "a.odt", "a.ppt", "a.xlsx", "a.png"] {
            assert_eq!(of(unread, 5), None, "{unread}");
        }
        assert_eq!(of("a.pdf", 0), None);
        assert_eq!(of("a.pdf", MAX_DOCUMENT_BYTES + 1), None);
        assert_eq!(of("a.txt", MAX_TEXT_BYTES + 1), None);
        assert_eq!(of("id_rsa.pdf", 5), None);
    }

    #[test]
    fn only_documents_never_read_are_queued_and_only_once() {
        let (_dir, db) = temp_db();
        db.write(|tx| {
            tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
            let folder = tx.last_insert_rowid();
            for (name, kind) in [
                ("new.pdf", "pdf"),
                ("new.docx", "document"),
                ("read.pdf", "pdf"),
                ("failed.pdf", "pdf"),
                ("old.doc", "document"),
                ("notes.txt", "text"),
            ] {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (?1, '/f/' || ?2, ?2, ?3, 9, 1)",
                    (folder, name, kind),
                )?;
            }
            tx.execute(
                "UPDATE files SET content_hash = x'01' WHERE name = 'read.pdf'",
                [],
            )?;
            tx.execute(
                "INSERT INTO jobs (file_id, kind, state) \
                 SELECT id, 'pdf', 'failed' FROM files WHERE name = 'failed.pdf'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.write(enqueue_missing).unwrap(), 2);
        assert_eq!(db.write(enqueue_missing).unwrap(), 0);
        let conn = db.reader().unwrap();
        let queued: String = conn
            .query_row(
                "SELECT group_concat(name || ':' || kind) FROM \
                   (SELECT f.name, j.kind FROM jobs j JOIN files f ON f.id = j.file_id \
                    WHERE j.state = 'queued' ORDER BY f.id)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(queued, "new.pdf:pdf,new.docx:text");
    }
}
