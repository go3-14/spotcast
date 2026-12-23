//! Applies a plan to the database in small transactions.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::Transaction;

use super::{BATCH, Existing, Found, Plan, ScanReport};
use crate::db::Database;
use crate::documents::TextFormat;
use crate::error::{Error, Result};
use crate::files::{ChangeSink, FileChange, FileEntry, FileKind};
use crate::image_text;
use crate::jobs::{self, JobKind};
use crate::photos;
use crate::scanned;

/// One step of the write. The steps run in phase order, and each phase runs in batches.
enum Op<'a> {
    Remove(i64),
    AddFolder(&'a Found),
    AddFile(&'a Found),
    Move(&'a Existing),
    Change(&'a Existing),
}

#[derive(Default, Clone, Copy)]
struct Tally {
    added: u64,
    changed: u64,
    moved: u64,
    removed: u64,
}

impl Tally {
    fn add(&mut self, other: Tally) {
        self.added += other.added;
        self.changed += other.changed;
        self.moved += other.moved;
        self.removed += other.removed;
    }
}

pub(super) struct Writer<'a> {
    pub db: &'a Database,
    pub sink: &'a dyn ChangeSink,
    pub folder_id: i64,
    /// Row id of each folder by path, so that new entries can name their parent.
    pub folder_ids: HashMap<String, i64>,
    pub cancel: &'a AtomicBool,
}

impl Writer<'_> {
    /// Applies the plan. Returns false if the folder was removed or the scan was
    /// cancelled part way through. Each batch is complete, so a stop between two
    /// batches leaves a state the next scan repairs.
    pub(super) fn run(&mut self, plan: &Plan, report: &mut ScanReport) -> Result<bool> {
        let phases: [Vec<Op<'_>>; 6] = [
            plan.replaced_files
                .iter()
                .map(|&id| Op::Remove(id))
                .collect(),
            plan.new_folders.iter().map(Op::AddFolder).collect(),
            plan.moves.iter().map(Op::Move).collect(),
            plan.replaced_folders
                .iter()
                .map(|&id| Op::Remove(id))
                .collect(),
            plan.new_files
                .iter()
                .map(Op::AddFile)
                .chain(plan.changed.iter().map(Op::Change))
                .collect::<Vec<_>>(),
            plan.removed.iter().map(|&id| Op::Remove(id)).collect(),
        ];
        for ops in &phases {
            if !self.run_phase(ops, report)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn run_phase(&mut self, ops: &[Op<'_>], report: &mut ScanReport) -> Result<bool> {
        for batch in ops.chunks(BATCH) {
            if self.cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let folder_id = self.folder_id;
            let folder_ids = &mut self.folder_ids;
            let sink = self.sink;
            let committed = self.db.write_then(
                |tx| write_batch(tx, folder_id, folder_ids, batch),
                |result| {
                    if let Some((changes, tally)) = result {
                        if !changes.is_empty() {
                            sink.apply(changes);
                        }
                        add_tally(report, *tally);
                    }
                },
            )?;
            if committed.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn add_tally(report: &mut ScanReport, tally: Tally) {
    report.added += tally.added;
    report.changed += tally.changed;
    report.moved += tally.moved;
    report.removed += tally.removed;
}

/// Runs one batch in its transaction. Returns None if the folder row is gone.
fn write_batch(
    tx: &Transaction<'_>,
    folder_id: i64,
    folder_ids: &mut HashMap<String, i64>,
    batch: &[Op<'_>],
) -> Result<Option<(Vec<FileChange>, Tally)>> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM folders WHERE id = ?1)",
        [folder_id],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let mut changes = Vec::new();
    let mut tally = Tally::default();
    for op in batch {
        let step = apply_op(tx, folder_id, folder_ids, op, &mut changes)?;
        tally.add(step);
    }
    Ok(Some((changes, tally)))
}

fn apply_op(
    tx: &Transaction<'_>,
    folder_id: i64,
    folder_ids: &mut HashMap<String, i64>,
    op: &Op<'_>,
    changes: &mut Vec<FileChange>,
) -> Result<Tally> {
    let mut tally = Tally::default();
    match op {
        Op::Remove(id) => {
            tally.removed = remove_tree(tx, *id, changes)?;
        }
        Op::AddFolder(found) => {
            let id = insert_row(tx, folder_id, folder_ids, found, changes)?;
            folder_ids.insert(found.path.clone(), id);
            tally.added = 1;
        }
        Op::AddFile(found) => {
            let id = insert_row(tx, folder_id, folder_ids, found, changes)?;
            let wanted = Processing::of(found);
            if let Some(format) = wanted.text {
                jobs::enqueue(tx, id, format.job(), 0)?;
            }
            if wanted.photo {
                jobs::enqueue(tx, id, JobKind::Image, photos::JOB_PRIORITY)?;
                queue_picture_text(tx, id)?;
            }
            tally.added = 1;
        }
        Op::Move(existing) => {
            let parent = parent_id(folder_ids, &existing.found)?;
            let before = stored_processing(tx, existing.id)?;
            tx.execute(
                "UPDATE files SET path = ?2, name = ?3, parent_id = ?4 WHERE id = ?1",
                (
                    existing.id,
                    &existing.found.path,
                    &existing.found.name,
                    parent,
                ),
            )?;
            settle_moved(tx, existing.id, &existing.found, before)?;
            // A job that waited for the file to show up again can run now.
            tx.execute(
                "UPDATE jobs SET not_before = 0, last_error = NULL \
                 WHERE file_id = ?1 AND state = 'queued'",
                [existing.id],
            )?;
            changes.push(upserted(existing, folder_id, parent));
            tally.moved = 1;
        }
        Op::Change(existing) => {
            let parent = parent_id(folder_ids, &existing.found)?;
            tx.execute(
                "UPDATE files SET kind = ?2, size = ?3, mtime_ns = ?4 WHERE id = ?1",
                (
                    existing.id,
                    existing.found.kind,
                    sql_size(existing.found.size),
                    existing.found.mtime_ns,
                ),
            )?;
            // The job runs again even if the change is in the same processing; its
            // content hash decides whether there is any work.
            // The name does not change here, so a photo stays a photo (and its name decides it).
            let wanted = Processing::of(&existing.found);
            clear_unwanted(tx, existing.id, wanted, false, wanted.photo)?;
            if let Some(format) = wanted.text {
                jobs::enqueue(tx, existing.id, format.job(), 0)?;
            }
            if wanted.photo {
                jobs::enqueue(tx, existing.id, JobKind::Image, photos::JOB_PRIORITY)?;
                queue_picture_text(tx, existing.id)?;
            }
            changes.push(upserted(existing, folder_id, parent));
            tally.changed = 1;
        }
    }
    Ok(tally)
}

fn insert_row(
    tx: &Transaction<'_>,
    folder_id: i64,
    folder_ids: &HashMap<String, i64>,
    found: &Found,
    changes: &mut Vec<FileChange>,
) -> Result<i64> {
    let parent = parent_id(folder_ids, found)?;
    tx.execute(
        "INSERT INTO files (folder_id, parent_id, path, name, kind, size, mtime_ns) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        (
            folder_id,
            parent,
            &found.path,
            &found.name,
            found.kind,
            sql_size(found.size),
            found.mtime_ns,
        ),
    )?;
    let id = tx.last_insert_rowid();
    changes.push(FileChange::Upserted(FileEntry {
        id,
        folder_id,
        parent_id: parent,
        path: found.path.clone(),
        name: found.name.clone(),
        kind: found.kind,
        size: found.size,
        mtime_ns: found.mtime_ns,
    }));
    Ok(id)
}

fn upserted(existing: &Existing, folder_id: i64, parent: Option<i64>) -> FileChange {
    let found = &existing.found;
    FileChange::Upserted(FileEntry {
        id: existing.id,
        folder_id,
        parent_id: parent,
        path: found.path.clone(),
        name: found.name.clone(),
        kind: found.kind,
        size: found.size,
        mtime_ns: found.mtime_ns,
    })
}

fn parent_id(folder_ids: &HashMap<String, i64>, found: &Found) -> Result<Option<i64>> {
    match &found.parent {
        None => Ok(None),
        Some(parent) => folder_ids
            .get(parent)
            .copied()
            .map(Some)
            .ok_or_else(|| Error::NotFound("parent folder".into())),
    }
}

/// Removes an entry and everything below it. Reports each removed id, and returns how
/// many there were. Nothing is removed if the id is already gone.
fn remove_tree(tx: &Transaction<'_>, id: i64, changes: &mut Vec<FileChange>) -> Result<u64> {
    let ids = subtree_ids(tx, id)?;
    if ids.is_empty() {
        return Ok(0);
    }
    tx.execute("DELETE FROM files WHERE id = ?1", [id])?;
    changes.extend(ids.iter().map(|&removed| FileChange::Removed(removed)));
    Ok(ids.len() as u64)
}

fn subtree_ids(tx: &Transaction<'_>, id: i64) -> Result<Vec<i64>> {
    let mut stmt = tx.prepare_cached(
        "WITH RECURSIVE tree(id) AS ( \
           SELECT id FROM files WHERE id = ?1 \
           UNION ALL \
           SELECT f.id FROM files f JOIN tree t ON f.parent_id = t.id \
         ) SELECT id FROM tree",
    )?;
    let ids = stmt
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// What is done with a file's contents. A file is either text, a photo or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Processing {
    text: Option<TextFormat>,
    photo: bool,
}

impl Processing {
    fn of(found: &Found) -> Self {
        Self {
            text: TextFormat::of(found.kind, found.size, &found.name),
            photo: photos::is_candidate(&found.name),
        }
    }
}

/// The processing of a stored file, from its name, kind and size.
fn stored_processing(tx: &Transaction<'_>, id: i64) -> Result<Processing> {
    let (name, kind, size): (String, FileKind, i64) = tx.query_row(
        "SELECT name, kind, size FROM files WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let size = u64::try_from(size).unwrap_or(0);
    Ok(Processing {
        text: TextFormat::of(kind, size, &name),
        photo: photos::is_candidate(&name),
    })
}

/// Brings a moved file's data in line with its new name. A moved file that keeps its
/// processing keeps its data and is not queued again. A file that now needs something
/// it never had is queued, such as a file renamed out of a secret name.
fn settle_moved(tx: &Transaction<'_>, id: i64, found: &Found, before: Processing) -> Result<()> {
    let after = Processing::of(found);
    clear_unwanted(tx, id, after, before != after, before.photo)?;
    if let Some(format) = after.text
        && lacks_text_state(tx, id)?
    {
        jobs::enqueue(tx, id, format.job(), 0)?;
    }
    if after.photo && lacks_photo_state(tx, id)? {
        jobs::enqueue(tx, id, JobKind::Image, photos::JOB_PRIORITY)?;
    }
    if after.photo && lacks_picture_text_state(tx, id)? {
        queue_picture_text(tx, id)?;
    }
    // A moved PDF keeps its data, but its scanned pages may never have been read, such as
    // when it was moved into a folder that has the switch on.
    if after.text == Some(TextFormat::Pdf) {
        scanned::requeue_unread(tx, id)?;
    }
    Ok(())
}

/// Queues the text read from a picture, if its folder has that switched on.
fn queue_picture_text(tx: &Transaction<'_>, id: i64) -> Result<()> {
    if image_text::wanted_for_file(tx, id)? {
        jobs::enqueue(tx, id, JobKind::ImageText, image_text::JOB_PRIORITY)?;
    }
    Ok(())
}

/// True if a picture has no text row and no picture text job, so it was never read.
fn lacks_picture_text_state(tx: &Transaction<'_>, id: i64) -> Result<bool> {
    let lacks: bool = tx.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM image_text WHERE file_id = ?1) AND NOT EXISTS \
           (SELECT 1 FROM jobs WHERE file_id = ?1 AND kind = 'image_text')",
        [id],
        |row| row.get(0),
    )?;
    Ok(lacks)
}

/// Removes the data of the kind the file no longer has. The content hash is shared by
/// text and photos, so it is cleared when the processing changed or when nothing is
/// wanted any more.
///
/// A picture that stays a picture keeps the text read from it. The image text job decides
/// whether that text still fits, by the hash of the contents. Removing it here would leave
/// a touched picture without its text, with nothing to bring it back.
fn clear_unwanted(
    tx: &Transaction<'_>,
    id: i64,
    wanted: Processing,
    changed: bool,
    was_photo: bool,
) -> Result<()> {
    let keeps_picture_text = was_photo && wanted.photo && !changed;
    // A file that changed its format loses the text and the job of the old one.
    if (wanted.text.is_none() || changed) && !keeps_picture_text {
        clear_text(tx, id)?;
    }
    if was_photo && !wanted.photo {
        image_text::clear_all(tx, id)?;
    }
    if !wanted.photo {
        clear_photo(tx, id)?;
    }
    if changed || !(wanted.text.is_some() || wanted.photo) {
        tx.execute("UPDATE files SET content_hash = NULL WHERE id = ?1", [id])?;
    }
    Ok(())
}

/// True if a file has no content hash and no text job, so it was never read for text.
fn lacks_text_state(tx: &Transaction<'_>, id: i64) -> Result<bool> {
    let lacks: bool = tx.query_row(
        "SELECT content_hash IS NULL AND NOT EXISTS \
           (SELECT 1 FROM jobs WHERE file_id = ?1 AND kind IN ('text', 'pdf')) \
         FROM files WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    Ok(lacks)
}

/// True if a file has no photo data and no image job, so it was never read as a photo.
fn lacks_photo_state(tx: &Transaction<'_>, id: i64) -> Result<bool> {
    let lacks: bool = tx.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM images WHERE file_id = ?1) AND NOT EXISTS \
           (SELECT 1 FROM jobs WHERE file_id = ?1 AND kind = 'image')",
        [id],
        |row| row.get(0),
    )?;
    Ok(lacks)
}

/// Removes the sections and text jobs of a file that must not be read as text.
fn clear_text(tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute("DELETE FROM sections WHERE file_id = ?1", [id])?;
    crate::embed::forget(tx, id)?;
    crate::documents::clear_scanned_pages(tx, id)?;
    tx.execute(
        "DELETE FROM jobs WHERE file_id = ?1 AND kind IN (?2, ?3, ?4)",
        (
            id,
            JobKind::Text.as_str(),
            JobKind::Pdf.as_str(),
            JobKind::ScannedPdf.as_str(),
        ),
    )?;
    Ok(())
}

/// Removes the photo data and image job of a file that is not a photo.
fn clear_photo(tx: &Transaction<'_>, id: i64) -> Result<()> {
    photos::remove_rows(tx, id)?;
    tx.execute(
        "DELETE FROM jobs WHERE file_id = ?1 AND kind = ?2",
        (id, JobKind::Image.as_str()),
    )?;
    Ok(())
}

fn sql_size(size: u64) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;
    use crate::documents;

    /// A PDF moved into a folder with reading on, with two scanned pages never read and no job.
    #[test]
    fn a_pdf_moved_into_a_folder_with_reading_on_queues_its_unread_pages() {
        let (_dir, db) = temp_db();
        let id = db
            .write(|tx| {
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
                documents::store_scanned_pages(tx, id, &[1, 2])?;
                Ok(id)
            })
            .unwrap();
        let found = Found {
            path: "/f/scan.pdf".to_string(),
            parent: Some("/f".to_string()),
            name: "scan.pdf".to_string(),
            kind: FileKind::Pdf,
            size: 9,
            mtime_ns: 1,
            depth: 1,
        };
        let before = Processing {
            text: Some(TextFormat::Pdf),
            photo: false,
        };
        db.write(|tx| settle_moved(tx, id, &found, before)).unwrap();
        db.write(|tx| settle_moved(tx, id, &found, before)).unwrap();
        let queued: i64 = db
            .reader()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM jobs WHERE file_id = ?1 AND kind = 'scanned_pdf'",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(queued, 1, "queued once, not again by the second move");
    }
}
