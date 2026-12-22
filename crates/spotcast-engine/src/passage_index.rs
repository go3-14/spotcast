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

    /// Forgets the passages of a file that the database no longer has. A passage that memory
    /// has with a `seq` above `read_to` was written after the read, so it is kept.
    fn forget_stale(&mut self, file_id: i64, live: &[(i64, i64)], read_to: i64) {
        let Some(passages) = self.passages_of.get(&file_id).cloned() else {
            return;
        };
        let live: HashSet<i64> = live.iter().map(|&(p, _)| p).collect();
        for passage_id in passages {
            let Some(seq) = self.vectors.as_ref().and_then(|v| v.seq_of(passage_id)) else {
                continue;
            };
            if !live.contains(&passage_id) && seq <= read_to {
                self.forget(passage_id);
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

    /// The best files for a query vector, best first, at most `limit` of them. Each file
    /// appears once, with its best passage. The hits are grouped by file in memory first, and
    /// only the best passage of each file is checked against the database. If one is gone, it
    /// is forgotten and the search is repeated, so the next passage of that file can count.
    /// Passages are asked for in growing numbers until enough files are found or none are
    /// left. Returns what it has if `cancelled` becomes true.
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
            // The best passage of each file, in score order: (passage id, seq, score).
            let (hits_found, best) = {
                let state = self.read();
                let Some(vectors) = &state.vectors else {
                    return Ok(out);
                };
                let hits = vectors.search(query, want, min_score, None, allowed.as_ref());
                let mut seen = HashSet::new();
                let mut best = Vec::new();
                for hit in &hits {
                    match state.file_of.get(&hit.file_id) {
                        Some(&file_id) => {
                            if only.is_some_and(|set| !set.contains(&file_id)) {
                                continue;
                            }
                            if seen.insert(file_id) {
                                best.push((hit.file_id, hit.seq, hit.score, Some(file_id)));
                            }
                        }
                        // Not mapped: checked against the database, which says the file.
                        None => best.push((hit.file_id, hit.seq, hit.score, None)),
                    }
                }
                (hits.len(), best)
            };
            if cancelled() {
                return Ok(out);
            }
            let pairs: Vec<(i64, i64)> = best.iter().map(|&(p, seq, _, _)| (p, seq)).collect();
            let files = embed::current_hits(conn, &self.model, &pairs)?;
            let mut gone = Vec::new();
            out.clear();
            let mut seen = HashSet::new();
            for ((passage_id, _, score, origin), file) in best.iter().zip(files) {
                match file {
                    Some(file) => {
                        if only.is_some_and(|set| !set.contains(&file.id)) || !seen.insert(file.id)
                        {
                            continue;
                        }
                        out.push(PassageHit {
                            passage_id: *passage_id,
                            score: *score,
                            file,
                        });
                        if out.len() == limit {
                            break;
                        }
                    }
                    None => gone.push((*passage_id, *origin)),
                }
            }
            if !gone.is_empty() {
                // A gone passage means its file changed. The whole file is brought up to date
                // at once, so the next round finds its new passages, not its old ones.
                let mut stale_files = HashSet::new();
                for (passage_id, origin) in gone {
                    self.forget(&[passage_id]);
                    if let Some(file_id) = origin {
                        stale_files.insert(file_id);
                    }
                }
                for file_id in stale_files {
                    let (live, newest) = embed::file_vectors(conn, &self.model, file_id)?;
                    self.write().forget_stale(file_id, &live, newest);
                }
                continue;
            }
            if out.len() == limit || hits_found < want {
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
