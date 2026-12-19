//! The photo vectors in memory, kept up to date from the database.
//!
//! The database is the truth. Memory is a copy that is made newer before each search,
//! and every hit is checked against the database before it is shown, so a photo that
//! was deleted or replaced is never returned.

use std::collections::HashSet;
use std::sync::{Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use rusqlite::Connection;
use spotcast_core::vector_search::PhotoVectors;
use spotcast_core::{ChangeSink, FileChange, FileEntry, Result, photos};

/// Rows read from the database at a time.
const BATCH: usize = 5_000;
/// How often a search is repeated because hits turned out to be gone.
const MAX_ROUNDS: usize = 20;

struct State {
    /// Made when the first row arrives, because its length is not known before.
    vectors: Option<PhotoVectors>,
    /// The highest `seq` read from the database, also of rows that were not used.
    read_to: i64,
}

/// A photo that matched.
#[derive(Debug, Clone, PartialEq)]
pub struct PhotoHit {
    pub file: FileEntry,
    pub score: f32,
}

pub struct PhotoIndex {
    model: String,
    state: RwLock<State>,
    /// One reader of the database at a time, so rows are never applied out of order.
    refreshing: Mutex<()>,
}

impl PhotoIndex {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            state: RwLock::new(State {
                vectors: None,
                read_to: 0,
            }),
            refreshing: Mutex::new(()),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many photos are in memory.
    pub fn len(&self) -> usize {
        self.read().vectors.as_ref().map_or(0, PhotoVectors::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads the rows that are newer than what memory has.
    pub fn refresh(&self, conn: &Connection) -> Result<()> {
        let _one_at_a_time = self
            .refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            let after = self.read().read_to;
            let rows = photos::vectors_after(conn, &self.model, after, BATCH)?;
            let Some(last) = rows.last().map(|r| r.seq) else {
                return Ok(());
            };
            let mut state = self.write();
            for row in rows {
                let State { vectors, .. } = &mut *state;
                let vectors = vectors.get_or_insert_with(|| PhotoVectors::new(row.bytes.len()));
                // A row older than the one in memory is never put over it.
                if vectors
                    .seq_of(row.file_id)
                    .is_some_and(|seq| seq >= row.seq)
                {
                    continue;
                }
                let values: Vec<i8> = row.bytes.iter().map(|&b| b as i8).collect();
                // A row of the wrong length is left out.
                let _ = vectors.upsert(row.file_id, row.seq, row.scale, &values);
            }
            state.read_to = last;
        }
    }

    /// The best photos for a query vector, best first. Only the files in `only` are
    /// looked at, if it is given. Each one is checked against the database. Photos that
    /// are gone are dropped from memory and the search is repeated, so the list is full
    /// again if there were more good ones.
    /// Returns what it has if `cancelled` becomes true.
    #[allow(clippy::too_many_arguments)]
    pub fn search(
        &self,
        conn: &Connection,
        query: &[f32],
        limit: usize,
        min_score: f32,
        skip: Option<i64>,
        only: Option<&HashSet<i64>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<PhotoHit>> {
        let mut good = Vec::new();
        for _ in 0..MAX_ROUNDS {
            let hits = match &self.read().vectors {
                Some(vectors) => vectors.search(query, limit, min_score, skip, only),
                None => return Ok(Vec::new()),
            };
            if hits.is_empty() || cancelled() {
                return Ok(Vec::new());
            }
            let pairs: Vec<(i64, i64)> = hits.iter().map(|h| (h.file_id, h.seq)).collect();
            let files = photos::current_hits(conn, &self.model, &pairs)?;
            let mut gone = Vec::new();
            good.clear();
            for (hit, file) in hits.iter().zip(files) {
                match file {
                    Some(file) => good.push(PhotoHit {
                        file,
                        score: hit.score,
                    }),
                    None => gone.push((hit.file_id, hit.seq)),
                }
            }
            if gone.is_empty() {
                return Ok(good);
            }
            self.forget(&gone);
        }
        Ok(good)
    }

    /// Drops rows that the database no longer has, unless memory has a newer one.
    fn forget(&self, rows: &[(i64, i64)]) {
        let mut state = self.write();
        if let Some(vectors) = state.vectors.as_mut() {
            for &(file_id, seq) in rows {
                if vectors.seq_of(file_id) == Some(seq) {
                    vectors.remove(file_id);
                }
            }
        }
    }
}

impl ChangeSink for PhotoIndex {
    /// Frees the memory of removed files. Correctness does not depend on this, because
    /// every hit is checked against the database.
    fn apply(&self, changes: &[FileChange]) {
        let removed: Vec<i64> = changes
            .iter()
            .filter_map(|c| match c {
                FileChange::Removed(id) => Some(*id),
                FileChange::Upserted(_) => None,
            })
            .collect();
        if removed.is_empty() {
            return;
        }
        let mut state = self.write();
        if let Some(vectors) = state.vectors.as_mut() {
            for id in removed {
                vectors.remove(id);
            }
        }
    }
}

/// Sends changes to several in-memory copies.
pub(crate) struct Sinks(pub Vec<std::sync::Arc<dyn ChangeSink>>);

impl ChangeSink for Sinks {
    fn apply(&self, changes: &[FileChange]) {
        for sink in &self.0 {
            sink.apply(changes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use spotcast_core::Database;
    use spotcast_core::photos::PhotoData;
    use spotcast_core::vectors::Quantized;

    const MODEL: &str = "test-model";
    const NEVER: &dyn Fn() -> bool = &|| false;

    struct Fixture {
        dir: tempfile::TempDir,
        db: Database,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("spotcast.db")).unwrap();
        db.write(|tx| spotcast_core::folders::add(tx, dir.path()).map(|_| ()))
            .unwrap();
        Fixture { dir, db }
    }

    impl Fixture {
        fn add(&self, name: &str, vector: &[f32]) -> i64 {
            let path = self.dir.path().join(name);
            let id = self
                .db
                .write(|tx| {
                    let folder: i64 = tx.query_row("SELECT id FROM folders", [], |r| r.get(0))?;
                    tx.execute(
                        "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                         VALUES (?1, ?2, ?3, 'image', 1, 1)",
                        (folder, path.display().to_string(), name),
                    )?;
                    Ok(tx.last_insert_rowid())
                })
                .unwrap();
            self.save(id, vector);
            id
        }

        fn save(&self, id: i64, vector: &[f32]) {
            let data = PhotoData {
                width: 300,
                height: 200,
                hash: vec![1],
                thumbnail: None,
                vector: Quantized::from_unit(vector),
            };
            self.db
                .write(|tx| photos::save(tx, id, MODEL, &data))
                .unwrap();
        }

        fn delete(&self, id: i64) {
            self.db
                .write(|tx| {
                    tx.execute("DELETE FROM files WHERE id = ?1", [id])?;
                    Ok(())
                })
                .unwrap();
        }
    }

    fn search(index: &PhotoIndex, f: &Fixture, query: &[f32], limit: usize) -> Vec<String> {
        let conn = f.db.reader().unwrap();
        index.refresh(&conn).unwrap();
        let hits = index
            .search(&conn, query, limit, 0.5, None, None, NEVER)
            .unwrap();
        hits.into_iter().map(|h| h.file.name).collect()
    }

    #[test]
    fn finds_photos_and_picks_up_new_ones() {
        let f = fixture();
        let index = PhotoIndex::new(MODEL);
        assert!(search(&index, &f, &[1.0, 0.0], 5).is_empty());
        f.add("a.jpg", &[0.6, 0.8]);
        f.add("b.jpg", &[1.0, 0.0]);
        f.add("c.jpg", &[0.0, 1.0]);
        assert_eq!(search(&index, &f, &[1.0, 0.0], 5), ["b.jpg", "a.jpg"]);
        assert_eq!(index.len(), 3);
        f.add("d.jpg", &[0.9, 0.436]);
        assert_eq!(
            search(&index, &f, &[1.0, 0.0], 5),
            ["b.jpg", "d.jpg", "a.jpg"]
        );
    }

    #[test]
    fn a_deleted_photo_is_dropped_and_the_next_one_takes_its_place() {
        let f = fixture();
        let index = PhotoIndex::new(MODEL);
        f.add("a.jpg", &[1.0, 0.0]);
        let b = f.add("b.jpg", &[0.99, 0.141]);
        f.add("c.jpg", &[0.9, 0.436]);
        assert_eq!(search(&index, &f, &[1.0, 0.0], 2), ["a.jpg", "b.jpg"]);
        f.delete(b);
        // Memory still has b. The check against the database removes it.
        assert_eq!(search(&index, &f, &[1.0, 0.0], 2), ["a.jpg", "c.jpg"]);
        assert_eq!(index.len(), 2);
    }

    #[test]
    fn only_the_photos_in_the_set_are_looked_at_before_the_limit() {
        let f = fixture();
        let index = PhotoIndex::new(MODEL);
        for i in 0..300 {
            f.add(&format!("good{i}.jpg"), &[1.0, 0.0]);
        }
        let weaker: Vec<i64> = (0..3)
            .map(|j| f.add(&format!("weak{j}.jpg"), &[0.6, 0.8]))
            .collect();
        let conn = f.db.reader().unwrap();
        index.refresh(&conn).unwrap();
        let only: HashSet<i64> = weaker.into_iter().collect();
        let hits = index
            .search(&conn, &[1.0, 0.0], 5, 0.5, None, Some(&only), NEVER)
            .unwrap();
        let names: Vec<String> = hits.into_iter().map(|h| h.file.name).collect();
        assert_eq!(names, ["weak0.jpg", "weak1.jpg", "weak2.jpg"]);
    }

    #[test]
    fn a_replaced_photo_shows_only_its_new_vector() {
        let f = fixture();
        let index = PhotoIndex::new(MODEL);
        let a = f.add("a.jpg", &[1.0, 0.0]);
        f.add("b.jpg", &[0.0, 1.0]);
        assert_eq!(search(&index, &f, &[1.0, 0.0], 5), ["a.jpg"]);
        f.save(a, &[0.0, 1.0]);
        assert!(search(&index, &f, &[1.0, 0.0], 5).is_empty());
        let mut both = search(&index, &f, &[0.0, 1.0], 5);
        both.sort();
        assert_eq!(both, ["a.jpg", "b.jpg"]);
    }

    #[test]
    fn a_replacement_that_memory_has_not_seen_yet_is_not_shown_stale() {
        let f = fixture();
        let index = PhotoIndex::new(MODEL);
        let a = f.add("a.jpg", &[1.0, 0.0]);
        let conn = f.db.reader().unwrap();
        index.refresh(&conn).unwrap();
        // The photo changes after the refresh, before the search.
        f.save(a, &[0.0, 1.0]);
        let conn = f.db.reader().unwrap();
        let hits = index
            .search(&conn, &[1.0, 0.0], 5, 0.5, None, None, NEVER)
            .unwrap();
        assert!(hits.is_empty());
        // The next refresh brings the new vector.
        assert_eq!(search(&index, &f, &[0.0, 1.0], 5), ["a.jpg"]);
    }

    #[test]
    fn removed_files_leave_memory_through_the_sink() {
        let f = fixture();
        let index = PhotoIndex::new(MODEL);
        let a = f.add("a.jpg", &[1.0, 0.0]);
        f.add("b.jpg", &[0.0, 1.0]);
        search(&index, &f, &[1.0, 0.0], 5);
        assert_eq!(index.len(), 2);
        index.apply(&[FileChange::Removed(a), FileChange::Removed(999)]);
        assert_eq!(index.len(), 1);
    }

    #[test]
    fn skip_and_min_score_are_passed_on() {
        let f = fixture();
        let index = PhotoIndex::new(MODEL);
        let a = f.add("a.jpg", &[1.0, 0.0]);
        f.add("b.jpg", &[0.0, 1.0]);
        let conn = f.db.reader().unwrap();
        index.refresh(&conn).unwrap();
        let hits = index
            .search(&conn, &[1.0, 0.0], 5, -1.0, Some(a), None, NEVER)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file.name, "b.jpg");
    }

    #[test]
    fn rows_of_another_model_or_length_are_ignored() {
        let f = fixture();
        let index = PhotoIndex::new(MODEL);
        f.add("a.jpg", &[1.0, 0.0]);
        f.add("long.jpg", &[1.0, 0.0, 0.0]);
        assert_eq!(search(&index, &f, &[1.0, 0.0], 5), ["a.jpg"]);
        assert_eq!(index.len(), 1);
    }

    /// Loads 100,000 rows of 768 numbers and searches them.
    #[test]
    #[ignore = "a measurement: run with --release -- --ignored --nocapture"]
    fn timing_of_100000_rows() {
        let f = fixture();
        f.db.write(|tx| {
            let folder: i64 = tx.query_row("SELECT id FROM folders", [], |r| r.get(0))?;
            let mut file = tx.prepare(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, ?2, ?3, 'image', 1, 1)",
            )?;
            let mut vector = tx.prepare(
                "INSERT INTO image_vectors (file_id, model, scale, vector) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut seed = 12345u64;
            for i in 0..100_000i64 {
                file.execute((folder, format!("/p/{i}.jpg"), format!("{i}.jpg")))?;
                let id = tx.last_insert_rowid();
                let bytes: Vec<u8> = (0..768)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        (seed >> 56) as u8
                    })
                    .collect();
                vector.execute((id, MODEL, 0.001f32, bytes))?;
            }
            Ok(())
        })
        .unwrap();
        let conn = f.db.reader().unwrap();
        let index = PhotoIndex::new(MODEL);
        let start = std::time::Instant::now();
        index.refresh(&conn).unwrap();
        println!("first load of {} rows: {:?}", index.len(), start.elapsed());
        let query = vec![0.036f32; 768];
        let mut times = Vec::new();
        for _ in 0..20 {
            let start = std::time::Instant::now();
            index.refresh(&conn).unwrap();
            let hits = index
                .search(&conn, &query, 24, f32::MIN, None, None, NEVER)
                .unwrap();
            times.push(start.elapsed());
            assert_eq!(hits.len(), 24);
        }
        times.sort();
        println!(
            "refresh + search + check: median {:?}, max {:?}",
            times[10], times[19]
        );
    }
}
