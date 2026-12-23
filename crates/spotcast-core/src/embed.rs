//! Passage embeddings: which files were cut into passages for which model, and the vector
//! of each passage. The work is done by the engine's embed job. See "Embedding passages"
//! in `docs/ENGINE.md`.
//!
//! A vector belongs to one model key. A new key (a new model, or a new way of cutting)
//! gets its own passages, and the passages of the old key go with their vectors, so one
//! index never mixes two models.

use std::ops::Range;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::error::Result;
use crate::files::{FileEntry, SELECT_ENTRY, row_to_entry};
use crate::jobs::{self, JobKind};
use crate::passages;
use crate::vectors::Quantized;

/// Priority of embed jobs: below text (0) and photos (-1), so meaning search comes last.
pub const JOB_PRIORITY: i64 = -2;

/// Words of at least this many letters that a section read by OCR needs before it gets
/// passages for meaning search. Text read from a picture (or a scanned page) is often a few
/// stray labels such as "A" or "8037 8037", which a text model matches to any query. Over
/// 943 short queries on 1,000 COCO pictures, a picture with 0 to 1 such words was right
/// 2% of the time (chance is 1.4%), 2 words 4%, 3 words 6%, 4 words 13%. Keyword search is
/// not affected: it reads the section text itself.
pub const OCR_MIN_WORDS: usize = 3;

/// Letters a word needs to count toward `OCR_MIN_WORDS`.
pub const OCR_MIN_LETTERS: usize = 3;

/// Whether OCR text has enough words to be embedded for meaning search. Words are runs of
/// Unicode letters; a run counts when it has at least `OCR_MIN_LETTERS` letters.
pub fn enough_ocr_words(text: &str) -> bool {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|word| word.chars().count() >= OCR_MIN_LETTERS)
        .take(OCR_MIN_WORDS)
        .count()
        == OCR_MIN_WORDS
}

/// One section of a file, as the embed job reads it. `read_by_ocr` is true for text read
/// from a picture or a scanned page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionText {
    pub id: i64,
    pub heading: Option<String>,
    pub text: String,
    pub read_by_ocr: bool,
}

/// A stored vector of a passage, as read from the database.
#[derive(Debug, Clone, PartialEq)]
pub struct PassageVector {
    pub passage_id: i64,
    pub file_id: i64,
    pub seq: i64,
    pub scale: f32,
    pub bytes: Vec<u8>,
}

/// Queues an embed job for every file that has text, has no finished passages for this
/// key and has no embed job in any state. A failed job is left alone, so it is not retried
/// at every start. Returns how many were queued.
pub fn enqueue_missing(tx: &Transaction<'_>, model: &str) -> Result<u64> {
    let ids: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT f.id FROM files f \
             WHERE EXISTS (SELECT 1 FROM sections s WHERE s.file_id = f.id) \
             AND NOT EXISTS (SELECT 1 FROM embedded_files e \
               WHERE e.file_id = f.id AND e.model = ?1 AND e.done = 1) \
             AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.file_id = f.id AND j.kind = 'embed')",
        )?;
        let rows = stmt.query_map([model], |row| row.get(0))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    for id in &ids {
        jobs::enqueue(tx, *id, JobKind::Embed, JOB_PRIORITY)?;
    }
    Ok(ids.len() as u64)
}

/// Removes what the passages of a file were built from: its row and its embed job. The
/// passages and vectors themselves go when the sections are deleted. Call this wherever
/// sections are deleted.
pub fn forget(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    tx.execute("DELETE FROM embedded_files WHERE file_id = ?1", [file_id])?;
    tx.execute(
        "DELETE FROM jobs WHERE file_id = ?1 AND kind = ?2",
        (file_id, JobKind::Embed.as_str()),
    )?;
    Ok(())
}

/// The model key a file's passages were cut for, and whether every one has a vector.
pub fn cut_state(conn: &Connection, file_id: i64) -> Result<Option<(String, bool)>> {
    let row = conn
        .query_row(
            "SELECT model, done FROM embedded_files WHERE file_id = ?1",
            [file_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? == 1)),
        )
        .optional()?;
    Ok(row)
}

/// The sections of a file, in order.
pub fn sections_of(conn: &Connection, file_id: i64) -> Result<Vec<SectionText>> {
    let mut stmt = conn.prepare_cached(
        "SELECT s.id, s.heading, s.text, s.ocr OR f.kind = 'image' \
         FROM sections s JOIN files f ON f.id = s.file_id \
         WHERE s.file_id = ?1 ORDER BY s.ord",
    )?;
    let rows = stmt.query_map([file_id], |row| {
        Ok(SectionText {
            id: row.get(0)?,
            heading: row.get(1)?,
            text: row.get(2)?,
            read_by_ocr: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Stores the passages of a file cut for `model`, and marks the file as not done. Nothing
/// is written unless the file's sections are still exactly `expected` (same ids, same
/// order), because a section that was rewritten has new ids. Returns false in that case.
pub fn save_passages(
    tx: &Transaction<'_>,
    file_id: i64,
    model: &str,
    expected: &[i64],
    cuts: &[(i64, Vec<Range<usize>>)],
) -> Result<bool> {
    let current: Vec<i64> = {
        let mut stmt =
            tx.prepare_cached("SELECT id FROM sections WHERE file_id = ?1 ORDER BY ord")?;
        let rows = stmt.query_map([file_id], |row| row.get(0))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    if current != expected {
        return Ok(false);
    }
    for (section_id, ranges) in cuts {
        passages::replace(tx, *section_id, ranges)?;
    }
    tx.execute(
        "INSERT INTO embedded_files (file_id, model, done) VALUES (?1, ?2, 0) \
         ON CONFLICT(file_id) DO UPDATE SET model = excluded.model, done = 0",
        params![file_id, model],
    )?;
    Ok(true)
}

/// The query behind `pending_ids`. It walks `sections(file_id, ord)`, then
/// `passages(section_id, ord)`, and asks `passage_vectors(passage_id, model)`, so no table is scanned.
pub(crate) const PENDING_SQL: &str = "SELECT p.id FROM sections s \
     JOIN passages p ON p.section_id = s.id \
     WHERE s.file_id = ?2 AND p.id > ?3 \
       AND NOT EXISTS (SELECT 1 FROM passage_vectors v WHERE v.passage_id = p.id AND v.model = ?1) \
     ORDER BY p.id LIMIT ?4";

/// Passage ids of one file that have no vector for this model, in id order, after `after`,
/// at most `limit`. Only this file is looked at, so a job never embeds another file's text.
pub fn pending_ids(
    conn: &Connection,
    model: &str,
    file_id: i64,
    after: i64,
    limit: usize,
) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(PENDING_SQL)?;
    let rows = stmt.query_map(params![model, file_id, after, limit as i64], |row| {
        row.get(0)
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Stores vectors for passages that still exist. A passage that was deleted in the
/// meantime is skipped without an error.
pub fn save_vectors(tx: &Transaction<'_>, model: &str, vectors: &[(i64, Quantized)]) -> Result<()> {
    let mut insert = tx.prepare_cached(
        "INSERT INTO passage_vectors (passage_id, model, scale, vector) \
         SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM passages WHERE id = ?1)",
    )?;
    for (passage_id, vector) in vectors {
        insert.execute(params![passage_id, model, vector.scale, vector.to_bytes()])?;
    }
    Ok(())
}

/// Marks every passage of a file as having a vector for this model. Does nothing if the
/// file was cut for another model in the meantime.
pub fn mark_done(tx: &Transaction<'_>, file_id: i64, model: &str) -> Result<()> {
    tx.execute(
        "UPDATE embedded_files SET done = 1 WHERE file_id = ?1 AND model = ?2",
        params![file_id, model],
    )?;
    Ok(())
}

/// Vectors of this model with a `seq` above `after_seq`, oldest first, at most `limit`.
pub fn vectors_after(
    conn: &Connection,
    model: &str,
    after_seq: i64,
    limit: usize,
) -> Result<Vec<PassageVector>> {
    let mut stmt = conn.prepare_cached(
        "SELECT v.passage_id, s.file_id, v.seq, v.scale, v.vector \
         FROM passage_vectors v \
         JOIN passages p ON p.id = v.passage_id \
         JOIN sections s ON s.id = p.section_id \
         WHERE v.model = ?1 AND v.seq > ?2 ORDER BY v.seq LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![model, after_seq, limit as i64], |row| {
        Ok(PassageVector {
            passage_id: row.get(0)?,
            file_id: row.get(1)?,
            seq: row.get(2)?,
            scale: row.get(3)?,
            bytes: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The vectors that the database has now for one file and model, as (passage id, seq), and
/// the highest `seq` ever given out at that moment. Read in one transaction. Passages of the
/// file that are not in the list were deleted or rewritten.
pub fn file_vectors(
    conn: &Connection,
    model: &str,
    file_id: i64,
) -> Result<(Vec<(i64, i64)>, i64)> {
    let tx = conn.unchecked_transaction()?;
    let rows = {
        let mut stmt = tx.prepare_cached(
            "SELECT v.passage_id, v.seq FROM sections s \
             JOIN passages p ON p.section_id = s.id \
             JOIN passage_vectors v ON v.passage_id = p.id \
             WHERE s.file_id = ?1 AND v.model = ?2",
        )?;
        let rows = stmt.query_map(params![file_id, model], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect::<std::result::Result<Vec<(i64, i64)>, _>>()?
    };
    // SQLite's own counter, not max(seq): that one falls when the newest rows are deleted.
    let newest: i64 = tx
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'passage_vectors'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    tx.finish()?;
    Ok((rows, newest))
}

/// Looks up passage hits found in memory. A hit counts only if the database still has
/// that vector, with that `seq`, for this model. Everything is read in one transaction,
/// so the answers fit together. One entry per hit, in order: the file the passage is in.
pub fn current_hits(
    conn: &Connection,
    model: &str,
    hits: &[(i64, i64)],
) -> Result<Vec<Option<FileEntry>>> {
    let tx = conn.unchecked_transaction()?;
    let sql = format!(
        "{SELECT_ENTRY} WHERE id = (SELECT s.file_id FROM passage_vectors v \
           JOIN passages p ON p.id = v.passage_id \
           JOIN sections s ON s.id = p.section_id \
           WHERE v.passage_id = ?1 AND v.seq = ?2 AND v.model = ?3)"
    );
    let mut stmt = tx.prepare_cached(&sql)?;
    let mut out = Vec::with_capacity(hits.len());
    for &(passage_id, seq) in hits {
        out.push(
            stmt.query_row(params![passage_id, seq, model], row_to_entry)
                .optional()?,
        );
    }
    drop(stmt);
    tx.finish()?;
    Ok(out)
}

#[cfg(test)]
mod tests;
