//! The in-memory file name index and its search.
//!
//! The index is rebuilt from the database at start and kept up to date from
//! change events. Searching runs the tiers in order and keeps the best hits.

pub(crate) mod matching;
#[cfg(test)]
mod tests;

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ops::Range;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use rusqlite::Connection;

use crate::error::Result;
use crate::files::{self, ChangeSink, FileChange, FileKind};
use crate::filters::Prepared;
use matching::{Entry, Query, Scratch};

/// How well a name matched. Earlier variants are better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NameTier {
    Exact,
    Prefix,
    WordPrefix,
    Contains,
    Path,
    Fuzzy,
    Spelling,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameHit {
    pub id: i64,
    pub path: String,
    pub name: String,
    pub kind: FileKind,
    pub mtime_ns: i64,
    pub tier: NameTier,
    pub score: u32,
    /// Byte ranges in `name`, on character boundaries, sorted and merged.
    pub matched: Vec<Range<usize>>,
}

/// Below this many entries a search runs on the calling thread.
const PARALLEL_MIN: usize = 5_000;
const MAX_THREADS: usize = 8;
/// How often a search thread checks for cancellation.
const CANCEL_EVERY: usize = 1_000;

type ScanFn<'f> = &'f (dyn Fn(usize, &Entry, &mut Scratch) -> Option<(NameTier, u32)> + Sync);

#[derive(Default)]
struct Inner {
    entries: Vec<Entry>,
    /// Entry id to its index in `entries`.
    slots: HashMap<i64, usize>,
}

impl Inner {
    fn put(&mut self, entry: Entry) {
        let slot = self.slots.get(&entry.id).copied();
        match slot {
            Some(slot) => self.entries[slot] = entry,
            None => {
                self.slots.insert(entry.id, self.entries.len());
                self.entries.push(entry);
            }
        }
    }

    fn remove(&mut self, id: i64) {
        let Some(slot) = self.slots.remove(&id) else {
            return;
        };
        self.entries.swap_remove(slot);
        if let Some(moved) = self.entries.get(slot) {
            self.slots.insert(moved.id, slot);
        }
    }
}

pub struct NameIndex {
    inner: RwLock<Inner>,
}

impl Default for NameIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl NameIndex {
    pub fn new() -> Self {
        NameIndex {
            inner: RwLock::new(Inner::default()),
        }
    }

    pub fn load(conn: &Connection) -> Result<Self> {
        let mut inner = Inner::default();
        files::for_each(conn, |file| inner.put(Entry::new(&file)))?;
        Ok(NameIndex {
            inner: RwLock::new(inner),
        })
    }

    pub fn len(&self) -> usize {
        self.read().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Best matches first. Only files that pass `filter` are looked at, if there is one.
    /// Returns an empty list if `cancelled` becomes true.
    pub fn search(
        &self,
        query: &str,
        limit: usize,
        filter: Option<&Prepared>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<NameHit> {
        self.search_with_threads(query, limit, filter, cancelled, MAX_THREADS)
    }

    /// The files that pass `filter`, newest first. Used for a query of filters only, so
    /// the hits have no name match: their tier is `Exact` and their score 0.
    pub fn matching(&self, filter: &Prepared, limit: usize) -> Vec<NameHit> {
        if limit == 0 {
            return Vec::new();
        }
        let inner = self.read();
        let entries = inner.entries.as_slice();
        let mut slots: Vec<usize> = (0..entries.len())
            .filter(|&slot| passes(Some(filter), &entries[slot]))
            .collect();
        let newest_first = |a: &usize, b: &usize| {
            let (x, y) = (&entries[*a], &entries[*b]);
            y.mtime_ns
                .cmp(&x.mtime_ns)
                .then_with(|| x.path.cmp(&y.path))
                .then(x.id.cmp(&y.id))
        };
        if slots.len() > limit {
            slots.select_nth_unstable_by(limit - 1, newest_first);
            slots.truncate(limit);
        }
        slots.sort_unstable_by(newest_first);
        slots
            .into_iter()
            .map(|slot| {
                let e = &entries[slot];
                NameHit {
                    id: e.id,
                    path: e.path.clone(),
                    name: e.name.clone(),
                    kind: e.kind,
                    mtime_ns: e.mtime_ns,
                    tier: NameTier::Exact,
                    score: 0,
                    matched: Vec::new(),
                }
            })
            .collect()
    }

    /// The ids of all files that pass `filter`.
    pub fn ids_matching(&self, filter: &Prepared) -> HashSet<i64> {
        let inner = self.read();
        inner
            .entries
            .iter()
            .filter(|e| passes(Some(filter), e))
            .map(|e| e.id)
            .collect()
    }

    fn search_with_threads(
        &self,
        query: &str,
        limit: usize,
        filter: Option<&Prepared>,
        cancelled: &(dyn Fn() -> bool + Sync),
        max_threads: usize,
    ) -> Vec<NameHit> {
        let Some(q) = Query::parse(query) else {
            return Vec::new();
        };
        if limit == 0 || cancelled() {
            return Vec::new();
        }
        let inner = self.read();
        let entries = inner.entries.as_slice();
        let primary = |_: usize, e: &Entry, s: &mut Scratch| {
            if !passes(filter, e) {
                return None;
            }
            matching::primary(e, &q, s)
        };
        let Some(mut found) = scan(entries, limit, cancelled, max_threads, &primary) else {
            return Vec::new();
        };
        // Spelling only runs when the better tiers did not fill the list.
        // Fewer than `limit` results means every match is in `found`.
        if q.spelled.is_some() && found.len() < limit {
            let seen: HashSet<usize> = found.iter().map(|c| c.slot).collect();
            let spelling = |slot: usize, e: &Entry, s: &mut Scratch| {
                if seen.contains(&slot) || !passes(filter, e) {
                    return None;
                }
                matching::spelling_match(e, &q, s)
            };
            let Some(more) = scan(entries, limit, cancelled, max_threads, &spelling) else {
                return Vec::new();
            };
            found.extend(more);
            found.sort();
            found.truncate(limit);
        }
        let mut scratch = Scratch::new();
        found
            .iter()
            .map(|c| build_hit(&entries[c.slot], &q, c, &mut scratch))
            .collect()
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// True if there is no filter, or the entry passes it.
fn passes(filter: Option<&Prepared>, entry: &Entry) -> bool {
    filter.is_none_or(|f| f.matches(&entry.path, entry.kind, entry.mtime_ns))
}

/// A change with its entry already built, so the lock is held only briefly.
enum Change {
    Put(Entry),
    Remove(i64),
}

impl ChangeSink for NameIndex {
    fn apply(&self, changes: &[FileChange]) {
        let prepared: Vec<Change> = changes
            .iter()
            .map(|change| match change {
                FileChange::Upserted(file) => Change::Put(Entry::new(file)),
                FileChange::Removed(id) => Change::Remove(*id),
            })
            .collect();
        let mut inner = self.write();
        for change in prepared {
            match change {
                Change::Put(entry) => inner.put(entry),
                Change::Remove(id) => inner.remove(id),
            }
        }
    }
}

/// A hit before its matched ranges are computed. Ordering is the result order.
struct Candidate<'a> {
    tier: NameTier,
    score: u32,
    name_len: usize,
    mtime_ns: i64,
    path: &'a str,
    id: i64,
    slot: usize,
}

impl Candidate<'_> {
    fn key(&self) -> (NameTier, Reverse<u32>, usize, Reverse<i64>, &str, i64) {
        (
            self.tier,
            Reverse(self.score),
            self.name_len,
            Reverse(self.mtime_ns),
            self.path,
            self.id,
        )
    }
}

impl PartialEq for Candidate<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for Candidate<'_> {}

impl PartialOrd for Candidate<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Candidate<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// Runs `f` over every entry and returns the best `limit` candidates in order.
/// None if cancelled.
fn scan<'a>(
    entries: &'a [Entry],
    limit: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
    max_threads: usize,
    f: ScanFn<'_>,
) -> Option<Vec<Candidate<'a>>> {
    let threads = if entries.len() < PARALLEL_MIN {
        1
    } else {
        max_threads.clamp(1, MAX_THREADS).min(entries.len())
    };
    let chunk = entries.len().div_ceil(threads).max(1);
    let parts: Vec<Option<BinaryHeap<Candidate<'a>>>> = if threads == 1 {
        vec![scan_chunk(entries, 0, limit, cancelled, f)]
    } else {
        std::thread::scope(|scope| {
            let handles: Vec<_> = entries
                .chunks(chunk)
                .enumerate()
                .map(|(i, part)| {
                    scope.spawn(move || scan_chunk(part, i * chunk, limit, cancelled, f))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect()
        })
    };
    let mut all = Vec::new();
    for part in parts {
        all.extend(part?.into_vec());
    }
    all.sort();
    all.truncate(limit);
    Some(all)
}

fn scan_chunk<'a>(
    entries: &'a [Entry],
    base: usize,
    limit: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
    f: ScanFn<'_>,
) -> Option<BinaryHeap<Candidate<'a>>> {
    let mut scratch = Scratch::new();
    // A max-heap, so the top is the worst candidate kept so far.
    let mut heap = BinaryHeap::with_capacity(limit.min(entries.len()));
    for (i, entry) in entries.iter().enumerate() {
        if i % CANCEL_EVERY == 0 && cancelled() {
            return None;
        }
        let slot = base + i;
        let Some((tier, score)) = f(slot, entry, &mut scratch) else {
            continue;
        };
        let cand = Candidate {
            tier,
            score,
            name_len: entry.name.len(),
            mtime_ns: entry.mtime_ns,
            path: &entry.path,
            id: entry.id,
            slot,
        };
        if heap.len() < limit {
            heap.push(cand);
        } else if let Some(mut worst) = heap.peek_mut()
            && cand < *worst
        {
            *worst = cand;
        }
    }
    Some(heap)
}

fn build_hit(entry: &Entry, q: &Query, cand: &Candidate<'_>, scratch: &mut Scratch) -> NameHit {
    let chars = entry.matched_chars(q, cand.tier, scratch);
    NameHit {
        id: entry.id,
        path: entry.path.clone(),
        name: entry.name.clone(),
        kind: entry.kind,
        mtime_ns: entry.mtime_ns,
        tier: cand.tier,
        score: cand.score,
        matched: byte_ranges(&entry.name, chars),
    }
}

/// Turns character ranges into merged byte ranges of `name`.
pub(crate) fn byte_ranges(name: &str, mut chars: Vec<Range<usize>>) -> Vec<Range<usize>> {
    chars.sort_by_key(|r| r.start);
    let offsets: Vec<usize> = name
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(name.len()))
        .collect();
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in chars {
        let (Some(&start), Some(&end)) = (offsets.get(r.start), offsets.get(r.end)) else {
            continue;
        };
        if start >= end {
            continue;
        }
        match out.last_mut() {
            Some(last) if start <= last.end => last.end = last.end.max(end),
            _ => out.push(start..end),
        }
    }
    out
}
