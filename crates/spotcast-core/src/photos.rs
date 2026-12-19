//! Photo data: sizes, thumbnails and vectors. See "Photos" in `docs/ENGINE.md`.

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::error::Result;
use crate::files::{FileEntry, SELECT_ENTRY, row_to_entry};
use crate::jobs::{self, JobKind};
use crate::policy;
use crate::vectors::Quantized;

/// Pictures whose longer side is shorter than this are taken to be icons. They get no
/// vector and no thumbnail.
pub const MIN_SIDE: u32 = 128;

const PHOTO_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];
/// Priority of photo jobs. Text jobs have 0, so text is searchable first.
pub const JOB_PRIORITY: i64 = -1;

/// True for names of pictures whose contents are read. Other picture formats are found
/// by name only.
pub fn is_candidate(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, ext)| ext.to_ascii_lowercase());
    extension.is_some_and(|ext| PHOTO_EXTENSIONS.contains(&ext.as_str()))
        && policy::may_read_contents(name)
}

/// Everything the photo job learned about one picture.
#[derive(Debug, Clone, PartialEq)]
pub struct PhotoData {
    pub width: u32,
    pub height: u32,
    pub hash: Vec<u8>,
    pub thumbnail: Option<Vec<u8>>,
    pub vector: Option<Quantized>,
}

/// Replaces the size, thumbnail and vector of a file, and its content hash. The vector
/// is deleted and inserted, never updated, so that it gets a new `seq`.
pub fn save(tx: &Transaction<'_>, file_id: i64, model: &str, data: &PhotoData) -> Result<()> {
    tx.execute("DELETE FROM images WHERE file_id = ?1", [file_id])?;
    tx.execute(
        "INSERT INTO images (file_id, width, height) VALUES (?1, ?2, ?3)",
        params![file_id, data.width, data.height],
    )?;
    tx.execute("DELETE FROM thumbnails WHERE file_id = ?1", [file_id])?;
    if let Some(jpeg) = &data.thumbnail {
        tx.execute(
            "INSERT INTO thumbnails (file_id, jpeg) VALUES (?1, ?2)",
            params![file_id, jpeg],
        )?;
    }
    tx.execute(
        "DELETE FROM image_vectors WHERE file_id = ?1 AND model = ?2",
        params![file_id, model],
    )?;
    if let Some(vector) = &data.vector {
        tx.execute(
            "INSERT INTO image_vectors (file_id, model, scale, vector) VALUES (?1, ?2, ?3, ?4)",
            params![file_id, model, vector.scale, vector.to_bytes()],
        )?;
    }
    tx.execute(
        "UPDATE files SET content_hash = ?1 WHERE id = ?2",
        params![data.hash, file_id],
    )?;
    Ok(())
}

/// Removes the size, thumbnail, vectors and content hash of a file. The image job is
/// left alone; the scanner removes it when the file stops being a photo.
pub fn clear(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    remove_rows(tx, file_id)?;
    tx.execute(
        "UPDATE files SET content_hash = NULL WHERE id = ?1",
        [file_id],
    )?;
    Ok(())
}

/// Deletes the size, thumbnail and vectors of a file. The content hash is left alone.
pub(crate) fn remove_rows(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    tx.execute("DELETE FROM images WHERE file_id = ?1", [file_id])?;
    tx.execute("DELETE FROM thumbnails WHERE file_id = ?1", [file_id])?;
    tx.execute("DELETE FROM image_vectors WHERE file_id = ?1", [file_id])?;
    Ok(())
}

/// True if the file has this content, and its size and vector for the model are stored
/// (or the picture is too small to have a vector).
pub fn is_done(conn: &Connection, file_id: i64, model: &str, hash: &[u8]) -> Result<bool> {
    let done: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM files f JOIN images i ON i.file_id = f.id \
           WHERE f.id = ?1 AND f.content_hash = ?2 AND ( \
             EXISTS (SELECT 1 FROM image_vectors v WHERE v.file_id = f.id AND v.model = ?3) \
             OR max(i.width, i.height) < ?4))",
        params![file_id, hash, model, MIN_SIDE],
        |row| row.get(0),
    )?;
    Ok(done)
}

/// Queues photos that need data for this model. A photo with a job in any state is left
/// alone, so a failed one is not retried at every start. Returns how many were queued.
pub fn enqueue_missing(tx: &Transaction<'_>, model: &str) -> Result<u64> {
    let mut queued = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT f.id, f.name, i.width, i.height, \
               EXISTS (SELECT 1 FROM image_vectors v WHERE v.file_id = f.id AND v.model = ?1), \
               EXISTS (SELECT 1 FROM jobs j WHERE j.file_id = f.id AND j.kind = 'image') \
             FROM files f LEFT JOIN images i ON i.file_id = f.id \
             WHERE f.kind = 'image'",
        )?;
        let rows = stmt.query_map([model], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<u32>>(2)?,
                row.get::<_, Option<u32>>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, bool>(5)?,
            ))
        })?;
        for row in rows {
            let (id, name, width, height, has_vector, has_job) = row?;
            if has_job || !is_candidate(&name) {
                continue;
            }
            let needs = match (width, height) {
                (None, _) | (_, None) => true,
                (Some(w), Some(h)) => !has_vector && w.max(h) >= MIN_SIDE,
            };
            if needs {
                queued.push(id);
            }
        }
    }
    for id in &queued {
        jobs::enqueue(tx, *id, JobKind::Image, JOB_PRIORITY)?;
    }
    Ok(queued.len() as u64)
}

/// Photos with a vector for this model.
pub fn count(conn: &Connection, model: &str) -> Result<u64> {
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM image_vectors WHERE model = ?1",
        [model],
        |row| row.get(0),
    )?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// One stored vector, as read from the database.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorRow {
    pub file_id: i64,
    pub seq: i64,
    pub scale: f32,
    pub bytes: Vec<u8>,
}

fn row_to_vector(row: &rusqlite::Row<'_>) -> rusqlite::Result<VectorRow> {
    Ok(VectorRow {
        file_id: row.get(0)?,
        seq: row.get(1)?,
        scale: row.get(2)?,
        bytes: row.get(3)?,
    })
}

/// Vectors of this model with a `seq` above `after_seq`, oldest first, at most `limit`.
pub fn vectors_after(
    conn: &Connection,
    model: &str,
    after_seq: i64,
    limit: usize,
) -> Result<Vec<VectorRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT file_id, seq, scale, vector FROM image_vectors \
         WHERE model = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![model, after_seq, limit as i64], row_to_vector)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The stored vector of one photo for this model, if it has one.
pub fn vector_of(conn: &Connection, model: &str, file_id: i64) -> Result<Option<VectorRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT file_id, seq, scale, vector FROM image_vectors \
         WHERE model = ?1 AND file_id = ?2",
    )?;
    Ok(stmt
        .query_row(params![model, file_id], row_to_vector)
        .optional()?)
}

/// The stored width and height of a photo, if its size is known.
pub fn size_of(conn: &Connection, file_id: i64) -> Result<Option<(u32, u32)>> {
    let mut stmt = conn.prepare_cached("SELECT width, height FROM images WHERE file_id = ?1")?;
    Ok(stmt
        .query_row([file_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?)
}

/// Looks up photos found in memory. A hit counts only if the database still has that
/// vector for that file, with that `seq`. Everything is read in one transaction, so the
/// answers fit together. The result has one entry per hit, in order.
pub fn current_hits(
    conn: &Connection,
    model: &str,
    hits: &[(i64, i64)],
) -> Result<Vec<Option<FileEntry>>> {
    let tx = conn.unchecked_transaction()?;
    let sql = format!(
        "{} WHERE id = (SELECT file_id FROM image_vectors \
           WHERE file_id = ?1 AND seq = ?2 AND model = ?3)",
        SELECT_ENTRY
    );
    let mut stmt = tx.prepare_cached(&sql)?;
    let mut out = Vec::with_capacity(hits.len());
    for &(file_id, seq) in hits {
        out.push(
            stmt.query_row(params![file_id, seq, model], row_to_entry)
                .optional()?,
        );
    }
    drop(stmt);
    tx.finish()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::db::test_support::temp_db;
    use crate::folders;

    const MODEL: &str = "test-model";

    fn add_photo(db: &Database, dir: &std::path::Path, name: &str) -> i64 {
        db.write(|tx| {
            let existing: Option<i64> = tx
                .query_row("SELECT id FROM folders LIMIT 1", [], |r| r.get(0))
                .ok();
            let folder_id = match existing {
                Some(id) => id,
                None => folders::add(tx, dir)?.id,
            };
            let path = dir.join(name).display().to_string();
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, ?2, ?3, 'image', 1, 1)",
                (folder_id, path, name),
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
    }

    fn data(width: u32, height: u32, hash: u8) -> PhotoData {
        PhotoData {
            width,
            height,
            hash: vec![hash; 4],
            thumbnail: Some(vec![1, 2, 3]),
            vector: Quantized::from_unit(&[0.6, 0.8]),
        }
    }

    fn vector_count(db: &Database) -> i64 {
        db.reader()
            .unwrap()
            .query_row("SELECT count(*) FROM image_vectors", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn candidates_by_extension_and_name() {
        for name in ["a.jpg", "B.JPEG", "c.Png", "d.webp", "e.gif", "f.bmp"] {
            assert!(is_candidate(name), "{name}");
        }
        for name in ["a.tif", "a.heic", "a.svg", "a.txt", "jpg", ".jpg"] {
            assert!(!is_candidate(name), "{name}");
        }
        assert!(!is_candidate("id_rsa.png"));
    }

    #[test]
    fn save_replaces_the_vector_and_gives_it_a_new_seq() {
        let (dir, db) = temp_db();
        let id = add_photo(&db, dir.path(), "a.jpg");
        db.write(|tx| save(tx, id, MODEL, &data(300, 200, 1)))
            .unwrap();
        let first: i64 = db
            .reader()
            .unwrap()
            .query_row("SELECT seq FROM image_vectors", [], |r| r.get(0))
            .unwrap();
        db.write(|tx| save(tx, id, MODEL, &data(300, 200, 2)))
            .unwrap();
        let second: i64 = db
            .reader()
            .unwrap()
            .query_row("SELECT seq FROM image_vectors", [], |r| r.get(0))
            .unwrap();
        assert!(second > first);
        assert_eq!(vector_count(&db), 1);
    }

    #[test]
    fn done_needs_the_same_hash_and_a_vector_unless_small() {
        let (dir, db) = temp_db();
        let big = add_photo(&db, dir.path(), "big.jpg");
        let icon = add_photo(&db, dir.path(), "icon.jpg");
        db.write(|tx| save(tx, big, MODEL, &data(300, 200, 1)))
            .unwrap();
        let mut small = data(64, 64, 1);
        small.vector = None;
        small.thumbnail = None;
        db.write(|tx| save(tx, icon, MODEL, &small)).unwrap();

        let conn = db.reader().unwrap();
        assert!(is_done(&conn, big, MODEL, &[1; 4]).unwrap());
        assert!(!is_done(&conn, big, MODEL, &[2; 4]).unwrap());
        assert!(!is_done(&conn, big, "other-model", &[1; 4]).unwrap());
        assert!(is_done(&conn, icon, MODEL, &[1; 4]).unwrap());
    }

    #[test]
    fn clear_removes_everything_about_the_photo() {
        let (dir, db) = temp_db();
        let id = add_photo(&db, dir.path(), "a.jpg");
        db.write(|tx| save(tx, id, MODEL, &data(300, 200, 1)))
            .unwrap();
        db.write(|tx| clear(tx, id)).unwrap();
        let conn = db.reader().unwrap();
        let rows: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM images) + (SELECT count(*) FROM thumbnails) \
                 + (SELECT count(*) FROM image_vectors)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
        let hash: Option<Vec<u8>> = conn
            .query_row("SELECT content_hash FROM files WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(hash, None);
    }

    #[test]
    fn enqueue_missing_skips_done_failed_and_non_candidates() {
        let (dir, db) = temp_db();
        let fresh = add_photo(&db, dir.path(), "fresh.jpg");
        let done = add_photo(&db, dir.path(), "done.png");
        let failed = add_photo(&db, dir.path(), "failed.jpg");
        let tiff = add_photo(&db, dir.path(), "scan.tif");
        db.write(|tx| save(tx, done, MODEL, &data(300, 200, 1)))
            .unwrap();
        db.write(|tx| {
            jobs::enqueue(tx, failed, JobKind::Image, JOB_PRIORITY)?;
            tx.execute("UPDATE jobs SET state = 'failed'", [])?;
            Ok(())
        })
        .unwrap();
        let queued = db.write(|tx| enqueue_missing(tx, MODEL)).unwrap();
        assert_eq!(queued, 1);
        let jobs_now: Vec<(i64, String)> = db
            .reader()
            .unwrap()
            .prepare("SELECT file_id, state FROM jobs WHERE kind = 'image' ORDER BY file_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let mut expected = vec![
            (fresh, "queued".to_string()),
            (failed, "failed".to_string()),
        ];
        expected.sort();
        assert_eq!(jobs_now, expected);
        assert!(!jobs_now.iter().any(|(id, _)| *id == tiff));
    }

    #[test]
    fn enqueue_missing_queues_a_new_model_for_known_photos() {
        let (dir, db) = temp_db();
        let id = add_photo(&db, dir.path(), "a.jpg");
        db.write(|tx| save(tx, id, "old-model", &data(300, 200, 1)))
            .unwrap();
        assert_eq!(db.write(|tx| enqueue_missing(tx, "old-model")).unwrap(), 0);
        assert_eq!(db.write(|tx| enqueue_missing(tx, MODEL)).unwrap(), 1);
        assert_eq!(count(&db.reader().unwrap(), MODEL).unwrap(), 0);
        assert_eq!(count(&db.reader().unwrap(), "old-model").unwrap(), 1);
    }

    #[test]
    fn vectors_are_read_in_order_after_a_seq() {
        let (dir, db) = temp_db();
        let ids: Vec<i64> = (0..5)
            .map(|i| add_photo(&db, dir.path(), &format!("p{i}.jpg")))
            .collect();
        for id in &ids {
            db.write(|tx| save(tx, *id, MODEL, &data(300, 200, 1)))
                .unwrap();
        }
        db.write(|tx| save(tx, ids[0], "other-model", &data(300, 200, 1)))
            .unwrap();
        let conn = db.reader().unwrap();
        let all = vectors_after(&conn, MODEL, 0, 100).unwrap();
        assert_eq!(all.iter().map(|r| r.file_id).collect::<Vec<_>>(), ids);
        assert!(all.windows(2).all(|w| w[0].seq < w[1].seq));
        assert_eq!(all[0].bytes.len(), 2);
        let page = vectors_after(&conn, MODEL, all[1].seq, 2).unwrap();
        assert_eq!(
            page.iter().map(|r| r.file_id).collect::<Vec<_>>(),
            ids[2..4]
        );
        assert!(
            vectors_after(&conn, MODEL, all[4].seq, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_photos_vector_and_size_can_be_read_alone() {
        let (dir, db) = temp_db();
        let id = add_photo(&db, dir.path(), "a.jpg");
        let other = add_photo(&db, dir.path(), "b.jpg");
        db.write(|tx| save(tx, id, MODEL, &data(300, 200, 1)))
            .unwrap();
        let conn = db.reader().unwrap();
        let row = vector_of(&conn, MODEL, id).unwrap().unwrap();
        assert_eq!((row.file_id, row.bytes.len()), (id, 2));
        assert!(vector_of(&conn, "other-model", id).unwrap().is_none());
        assert!(vector_of(&conn, MODEL, other).unwrap().is_none());
        assert_eq!(size_of(&conn, id).unwrap(), Some((300, 200)));
        assert_eq!(size_of(&conn, other).unwrap(), None);
    }

    #[test]
    fn a_hit_counts_only_with_its_file_and_seq() {
        let (dir, db) = temp_db();
        let a = add_photo(&db, dir.path(), "a.jpg");
        let b = add_photo(&db, dir.path(), "b.jpg");
        db.write(|tx| save(tx, a, MODEL, &data(300, 200, 1)))
            .unwrap();
        db.write(|tx| save(tx, b, MODEL, &data(300, 200, 1)))
            .unwrap();
        let conn = db.reader().unwrap();
        let rows = vectors_after(&conn, MODEL, 0, 10).unwrap();
        let (sa, sb) = (rows[0].seq, rows[1].seq);
        let found = current_hits(&conn, MODEL, &[(a, sa), (b, sb)]).unwrap();
        assert_eq!(found[0].as_ref().unwrap().name, "a.jpg");
        assert_eq!(found[1].as_ref().unwrap().name, "b.jpg");
        // The wrong seq, the wrong model and a missing file are all refused.
        let none = current_hits(&conn, MODEL, &[(a, sb), (a, sa + 100), (999, sa)]).unwrap();
        assert!(none.iter().all(Option::is_none));
        assert!(current_hits(&conn, "other", &[(a, sa)]).unwrap()[0].is_none());
        // A replaced photo has a new seq, so the old one no longer counts.
        db.write(|tx| save(tx, a, MODEL, &data(300, 200, 2)))
            .unwrap();
        let conn = db.reader().unwrap();
        assert!(current_hits(&conn, MODEL, &[(a, sa)]).unwrap()[0].is_none());
        // A removed file does not count either.
        db.write(|tx| {
            tx.execute("DELETE FROM files WHERE id = ?1", [b])?;
            Ok(())
        })
        .unwrap();
        let conn = db.reader().unwrap();
        assert!(current_hits(&conn, MODEL, &[(b, sb)]).unwrap()[0].is_none());
    }
}
