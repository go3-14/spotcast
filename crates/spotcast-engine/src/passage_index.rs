//! Passage vectors in memory, kept up to date from the database, for meaning search.
//!
//! As for photos, the database is the truth. Memory is made newer before each search, and
//! every hit is checked against the database, so a passage that was deleted or rewritten
//! is never returned. Hits are grouped by file: each file appears once, with its best
//! passage. See "Embedding passages" in `docs/ENGINE.md`.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use rusqlite::Connection;
use spotcast_core::embed;
use spotcast_core::vector_search::PhotoVectors;
use spotcast_core::{ChangeSink, FileChange, FileEntry, Result};

/// Rows read from the database at a time.
const BATCH: usize = 5_000;
/// How often a search is repeated because hits turned out to be gone.
const MAX_ROUNDS: usize = 20;
/// Passages asked for at first, per file wanted. More are asked for if files are crowded out.
const FIRST_FACTOR: usize = 4;

/// The best passage of one file that matched.
#[derive(Debug, Clone, PartialEq)]
pub struct PassageHit {
    pub passage_id: i64,
    pub score: f32,
    pub file: FileEntry,
}

#[derive(Default)]
struct State {
    /// Made when the first row arrives, because its length is not known before.
    vectors: Option<PhotoVectors>,
    /// The highest `seq` read from the database, also of rows that were not used.
    read_to: i64,
    /// Which file each passage in memory belongs to.
    file_of: HashMap<i64, i64>,
    /// The passages in memory of each file.
    passages_of: HashMap<i64, HashSet<i64>>,
}

impl State {
    fn insert(&mut self, passage_id: i64, file_id: i64) {
        if let Some(old) = self.file_of.insert(passage_id, file_id)
            && old != file_id
            && let Some(set) = self.passages_of.get_mut(&old)
        {
            set.remove(&passage_id);
        }
        self.passages_of
            .entry(file_id)
            .or_default()
            .insert(passage_id);
    }

    fn forget(&mut self, passage_id: i64) {
        if let Some(vectors) = self.vectors.as_mut() {
            vectors.remove(passage_id);
        }
        if let Some(file_id) = self.file_of.remove(&passage_id)
            && let Some(set) = self.passages_of.get_mut(&file_id)
        {
            set.remove(&passage_id);
            if set.is_empty() {
                self.passages_of.remove(&file_id);
            }
        }
    }

    fn forget_file(&mut self, file_id: i64) {
        let Some(passages) = self.passages_of.remove(&file_id) else {
            return;
        };
        for passage_id in passages {
            self.file_of.remove(&passage_id);
            if let Some(vectors) = self.vectors.as_mut() {
                vectors.remove(passage_id);
            }
        }
    }
}

pub struct PassageIndex {
    model: String,
    state: RwLock<State>,
    /// One reader of the database at a time, so rows are never applied out of order.
    refreshing: Mutex<()>,
}

impl PassageIndex {
    /// An index of the vectors of one model key.
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            state: RwLock::new(State::default()),
            refreshing: Mutex::new(()),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many passages are in memory.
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
            let rows = embed::vectors_after(conn, &self.model, after, BATCH)?;
            let Some(last) = rows.last().map(|r| r.seq) else {
                return Ok(());
            };
            let mut state = self.write();
            for row in rows {
                let State { vectors, .. } = &mut *state;
                let dim = row.bytes.len();
                let vectors = vectors.get_or_insert_with(|| PhotoVectors::new(dim));
                // A row older than the one in memory is never put over it.
                if vectors
                    .seq_of(row.passage_id)
                    .is_some_and(|seq| seq >= row.seq)
                {
                    continue;
                }
                let values: Vec<i8> = row.bytes.iter().map(|&b| b as i8).collect();
                // A row of the wrong length is left out.
                if vectors
                    .upsert(row.passage_id, row.seq, row.scale, &values)
                    .is_ok()
                {
                    state.insert(row.passage_id, row.file_id);
                }
            }
            state.read_to = last;
        }
    }

    /// The best file for a query vector, best first, at most `limit` files. Each file
    /// appears once, with its best passage. Only the files in `only` are considered, if
    /// it is given. Passages are asked for in growing numbers until enough files are found
    /// or none are left, so many passages of one file cannot push others out. Hits are
    /// checked against the database, and a gone one is dropped from memory. Returns what
    /// it has if `cancelled` becomes true.
    pub fn search(
        &self,
        conn: &Connection,
        query: &[f32],
        limit: usize,
        min_score: f32,
        only: Option<&HashSet<i64>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<PassageHit>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut want = limit.saturating_mul(FIRST_FACTOR).max(limit);
        let mut out: Vec<PassageHit> = Vec::new();
        for _ in 0..MAX_ROUNDS {
            let allowed = self.allowed_passages(only);
            let hits = match &self.read().vectors {
                Some(vectors) => vectors.search(query, want, min_score, None, allowed.as_ref()),
                None => return Ok(out),
            };
            if cancelled() {
                return Ok(out);
            }
            let pairs: Vec<(i64, i64)> = hits.iter().map(|h| (h.file_id, h.seq)).collect();
            let files = embed::current_hits(conn, &self.model, &pairs)?;
            let mut gone = Vec::new();
            out.clear();
            let mut seen = HashSet::new();
            for (hit, file) in hits.iter().zip(files) {
                match file {
                    Some(file) => {
                        if only.is_some_and(|set| !set.contains(&file.id)) || !seen.insert(file.id)
                        {
                            continue;
                        }
                        out.push(PassageHit {
                            passage_id: hit.file_id,
                            score: hit.score,
                            file,
                        });
                        if out.len() == limit {
                            break;
                        }
                    }
                    None => gone.push(hit.file_id),
                }
            }
            if !gone.is_empty() {
                self.forget(&gone);
            }
            if out.len() == limit || (gone.is_empty() && hits.len() < want) {
                return Ok(out);
            }
            // Not enough files yet: ask for more passages and look again.
            want = want.saturating_mul(2);
        }
        Ok(out)
    }

    /// The passages of the files in `only`, or None for no restriction.
    fn allowed_passages(&self, only: Option<&HashSet<i64>>) -> Option<HashSet<i64>> {
        let files = only?;
        let state = self.read();
        Some(
            files
                .iter()
                .filter_map(|f| state.passages_of.get(f))
                .flatten()
                .copied()
                .collect(),
        )
    }

    /// Drops passages that the database no longer has.
    fn forget(&self, passages: &[i64]) {
        let mut state = self.write();
        for &passage_id in passages {
            state.forget(passage_id);
        }
    }
}

impl ChangeSink for PassageIndex {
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
        for id in removed {
            state.forget_file(id);
        }
    }
}

#[cfg(test)]
mod tests;
