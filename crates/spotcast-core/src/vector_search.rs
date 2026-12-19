//! Fast comparison of a query with many stored photo vectors, all in memory.
//!
//! Rows are 8-bit integers with one scale each, in one flat array. The query is
//! turned into 16-bit integers, so a row is compared with plain integer
//! arithmetic that the compiler turns into SIMD instructions.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

/// Above this many rows a search uses several threads.
const PARALLEL_ROWS: usize = 20_000;
const MAX_THREADS: usize = 4;
/// Rows below this count are not worth a thread of their own.
const MIN_ROWS_PER_THREAD: usize = 8_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the vector has {got} numbers, but this index holds vectors of {expected}")]
pub struct WrongLength {
    pub expected: usize,
    pub got: usize,
}

/// One search result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub file_id: i64,
    pub seq: i64,
    pub score: f32,
}

/// All photo vectors of one model.
#[derive(Debug, Clone)]
pub struct PhotoVectors {
    dim: usize,
    ids: Vec<i64>,
    seqs: Vec<i64>,
    scales: Vec<f32>,
    data: Vec<i8>,
    rows: HashMap<i64, usize>,
    last_seq: i64,
}

impl PhotoVectors {
    pub fn new(dim: usize) -> Self {
        Self {
            dim,
            ids: Vec::new(),
            seqs: Vec::new(),
            scales: Vec::new(),
            data: Vec::new(),
            rows: HashMap::new(),
            last_seq: 0,
        }
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// The highest `seq` given to `upsert` since the start or the last `clear`.
    /// Removing a row does not lower it, so a reader asks only for newer rows.
    pub fn last_seq(&self) -> i64 {
        self.last_seq
    }

    pub fn contains(&self, file_id: i64) -> bool {
        self.rows.contains_key(&file_id)
    }

    /// The `seq` stored for a file.
    pub fn seq_of(&self, file_id: i64) -> Option<i64> {
        self.rows.get(&file_id).map(|&row| self.seqs[row])
    }

    pub fn clear(&mut self) {
        self.ids.clear();
        self.seqs.clear();
        self.scales.clear();
        self.data.clear();
        self.rows.clear();
        self.last_seq = 0;
    }

    /// Adds a row, or replaces the row of the same file.
    pub fn upsert(
        &mut self,
        file_id: i64,
        seq: i64,
        scale: f32,
        values: &[i8],
    ) -> Result<(), WrongLength> {
        if values.len() != self.dim {
            return Err(WrongLength {
                expected: self.dim,
                got: values.len(),
            });
        }
        self.last_seq = self.last_seq.max(seq);
        if let Some(&row) = self.rows.get(&file_id) {
            self.seqs[row] = seq;
            self.scales[row] = scale;
            self.data[row * self.dim..(row + 1) * self.dim].copy_from_slice(values);
        } else {
            self.rows.insert(file_id, self.ids.len());
            self.ids.push(file_id);
            self.seqs.push(seq);
            self.scales.push(scale);
            self.data.extend_from_slice(values);
        }
        Ok(())
    }

    /// Removes the row of a file. Returns whether there was one.
    pub fn remove(&mut self, file_id: i64) -> bool {
        let Some(row) = self.rows.remove(&file_id) else {
            return false;
        };
        let last = self.ids.len() - 1;
        if row != last {
            // Move the last row into the hole.
            self.data
                .copy_within(last * self.dim..(last + 1) * self.dim, row * self.dim);
            self.ids[row] = self.ids[last];
            self.seqs[row] = self.seqs[last];
            self.scales[row] = self.scales[last];
            self.rows.insert(self.ids[row], row);
        }
        self.ids.pop();
        self.seqs.pop();
        self.scales.pop();
        self.data.truncate(last * self.dim);
        true
    }

    /// The best `limit` rows with a score of at least `min_score`, best first.
    /// Equal scores are ordered by lower file id. Only the file ids in `only` are looked
    /// at, if it is given. A query of the wrong length, or with no usable numbers, finds
    /// nothing.
    pub fn search(
        &self,
        query: &[f32],
        limit: usize,
        min_score: f32,
        skip: Option<i64>,
        only: Option<&HashSet<i64>>,
    ) -> Vec<Hit> {
        if limit == 0 || self.is_empty() {
            return Vec::new();
        }
        let Some(query) = Query::new(query, self.dim) else {
            return Vec::new();
        };
        let rows = self.len();
        let threads = self.thread_count(rows);
        let mut best = if threads <= 1 {
            self.scan(0..rows, &query, limit, min_score, skip, only)
        } else {
            let per = rows.div_ceil(threads);
            let parts: Vec<Vec<Hit>> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..threads)
                    .map(|i| {
                        let range = (i * per).min(rows)..((i + 1) * per).min(rows);
                        let query = &query;
                        scope.spawn(move || self.scan(range, query, limit, min_score, skip, only))
                    })
                    .collect();
                // A scan cannot panic, but if it did, its rows would simply be missing.
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            parts.into_iter().flatten().collect()
        };
        best.sort_by(compare_hits);
        best.truncate(limit);
        best
    }

    fn thread_count(&self, rows: usize) -> usize {
        if rows <= PARALLEL_ROWS {
            return 1;
        }
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        MAX_THREADS.min(cpus).min(rows / MIN_ROWS_PER_THREAD).max(1)
    }

    /// The best rows among `range`, in no particular order.
    fn scan(
        &self,
        range: std::ops::Range<usize>,
        query: &Query,
        limit: usize,
        min_score: f32,
        skip: Option<i64>,
        only: Option<&HashSet<i64>>,
    ) -> Vec<Hit> {
        let mut heap: BinaryHeap<Worst> = BinaryHeap::with_capacity(limit.min(range.len()) + 1);
        let dim = self.dim;
        for row in range {
            let file_id = self.ids[row];
            if skip == Some(file_id) || only.is_some_and(|ids| !ids.contains(&file_id)) {
                continue;
            }
            let values = &self.data[row * dim..(row + 1) * dim];
            let score = dot(values, &query.values) as f32 * self.scales[row] * query.scale;
            if score < min_score || !score.is_finite() {
                continue;
            }
            // A full heap only takes a row that beats its worst one.
            if heap.len() >= limit && heap.peek().is_some_and(|worst| score < worst.0.score) {
                continue;
            }
            heap.push(Worst(Hit {
                file_id,
                seq: self.seqs[row],
                score,
            }));
            if heap.len() > limit {
                heap.pop();
            }
        }
        heap.into_iter().map(|w| w.0).collect()
    }
}

/// Best first: higher score, then lower file id.
fn compare_hits(a: &Hit, b: &Hit) -> Ordering {
    b.score
        .partial_cmp(&a.score)
        .unwrap_or(Ordering::Equal)
        .then(a.file_id.cmp(&b.file_id))
}

/// A hit ordered so that the worst one is the greatest, for a heap that drops it.
struct Worst(Hit);

impl PartialEq for Worst {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Worst {}
impl PartialOrd for Worst {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Worst {
    fn cmp(&self, other: &Self) -> Ordering {
        // `compare_hits` puts the best first, so the worst compares greatest.
        compare_hits(&self.0, &other.0)
    }
}

/// The query as 16-bit integers, with the scale that turns a dot product back
/// into a cosine.
struct Query {
    values: Vec<i16>,
    scale: f32,
}

impl Query {
    fn new(query: &[f32], dim: usize) -> Option<Self> {
        if query.len() != dim || dim == 0 || query.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let norm = query
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            .sqrt();
        let largest = query.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        if norm < 1e-12 || largest <= 0.0 {
            return None;
        }
        // Rows hold at most 127. The sum of `dim` products must fit in an i32.
        let limit = (i32::MAX as u64 / (127 * dim as u64)).min(i16::MAX as u64) as f32;
        let step = largest / limit;
        let values = query
            .iter()
            .map(|&v| (v / step).round().clamp(-limit, limit) as i16)
            .collect();
        // Dividing by the norm makes the score a cosine, even for a query that is not unit length.
        Some(Self {
            values,
            scale: (f64::from(step) / norm) as f32,
        })
    }
}

/// Integer dot product. Written as a plain loop so the compiler vectorises it.
#[inline]
fn dot(row: &[i8], query: &[i16]) -> i32 {
    row.iter()
        .zip(query)
        .map(|(&a, &b)| i32::from(a) * i32::from(b))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn unit(&mut self) -> f32 {
            (self.next() >> 40) as f32 / (1u64 << 24) as f32
        }
        /// Roughly normal: the sum of 4 uniform numbers.
        fn normalish(&mut self) -> f32 {
            self.unit() + self.unit() + self.unit() + self.unit() - 2.0
        }
        fn unit_vector(&mut self, dim: usize) -> Vec<f32> {
            let mut v: Vec<f32> = (0..dim).map(|_| self.normalish()).collect();
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            v.iter_mut().for_each(|x| *x /= norm);
            v
        }
    }

    /// Same rule as the stored form: the largest value becomes 127.
    fn quantize(v: &[f32]) -> (f32, Vec<i8>) {
        let largest = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let scale = largest / 127.0;
        let values = v
            .iter()
            .map(|x| (x / scale).round().clamp(-127.0, 127.0) as i8)
            .collect();
        (scale, values)
    }

    fn fill(rng: &mut Rng, n: usize, dim: usize) -> (PhotoVectors, Vec<Vec<f32>>) {
        let mut store = PhotoVectors::new(dim);
        let mut originals = Vec::new();
        for i in 0..n {
            let v = rng.unit_vector(dim);
            let (scale, q) = quantize(&v);
            store.upsert(i as i64, 100 + i as i64, scale, &q).unwrap();
            originals.push(v);
        }
        (store, originals)
    }

    fn exact(originals: &[Vec<f32>], query: &[f32]) -> Vec<(i64, f32)> {
        let mut all: Vec<(i64, f32)> = originals
            .iter()
            .enumerate()
            .map(|(i, v)| (i as i64, v.iter().zip(query).map(|(a, b)| a * b).sum()))
            .collect();
        all.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap().then(a.0.cmp(&b.0)));
        all
    }

    /// A unit vector whose cosine with `base` is about `closeness`.
    fn near(rng: &mut Rng, base: &[f32], closeness: f32) -> Vec<f32> {
        let noise = rng.unit_vector(base.len());
        let other = (1.0 - closeness * closeness).sqrt();
        let mixed: Vec<f32> = base
            .iter()
            .zip(&noise)
            .map(|(a, b)| closeness * a + other * b)
            .collect();
        let norm = mixed.iter().map(|x| x * x).sum::<f32>().sqrt();
        mixed.iter().map(|x| x / norm).collect()
    }

    fn add(store: &mut PhotoVectors, originals: &mut Vec<Vec<f32>>, v: Vec<f32>) {
        let (scale, q) = quantize(&v);
        let id = originals.len() as i64;
        store.upsert(id, 100 + id, scale, &q).unwrap();
        originals.push(v);
    }

    /// Photos that really match a query lead the list by a clear margin, as in real
    /// use, so the exact top 10 can be compared. With random vectors only, the 10th
    /// and 11th scores differ by less than the rounding error.
    #[test]
    fn matches_a_plain_scan() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut store = PhotoVectors::new(768);
        let mut originals = Vec::new();
        for _ in 0..4000 {
            let v = rng.unit_vector(768);
            add(&mut store, &mut originals, v);
        }
        let queries: Vec<Vec<f32>> = (0..100).map(|_| rng.unit_vector(768)).collect();
        for query in &queries {
            // Ten matches, 0.05 apart, from 0.70 down to 0.25.
            for rank in 0..10 {
                let v = near(&mut rng, query, 0.70 - 0.05 * rank as f32);
                add(&mut store, &mut originals, v);
            }
        }
        assert_eq!(store.len(), 5000);
        let mut same = 0;
        let mut worst_error = 0.0f32;
        for query in &queries {
            let want = exact(&originals, query);
            let got = store.search(query, 10, f32::MIN, None, None);
            assert_eq!(got.len(), 10);
            for hit in &got {
                let truth = want.iter().find(|w| w.0 == hit.file_id).unwrap().1;
                worst_error = worst_error.max((truth - hit.score).abs());
            }
            let a: Vec<i64> = got.iter().map(|h| h.file_id).collect();
            let b: Vec<i64> = want[..10].iter().map(|w| w.0).collect();
            if a == b {
                same += 1;
            }
        }
        assert!(worst_error < 0.005, "score error {worst_error}");
        assert!(
            same >= 99,
            "only {same} of 100 queries gave the same top 10"
        );
    }

    #[test]
    fn scores_of_random_vectors_are_close() {
        let mut rng = Rng(99);
        let (store, originals) = fill(&mut rng, 2000, 768);
        for _ in 0..20 {
            let query = rng.unit_vector(768);
            let want = exact(&originals, &query);
            for hit in store.search(&query, 10, f32::MIN, None, None) {
                let truth = want.iter().find(|w| w.0 == hit.file_id).unwrap().1;
                assert!((truth - hit.score).abs() < 0.005);
            }
        }
    }

    #[test]
    fn many_rows_use_threads_and_agree_with_one_thread() {
        let mut rng = Rng(7);
        let (store, _) = fill(&mut rng, PARALLEL_ROWS + 5000, 64);
        let query = rng.unit_vector(64);
        let got = store.search(&query, 20, f32::MIN, Some(3), None);
        let all = store.scan(
            0..store.len(),
            &Query::new(&query, 64).unwrap(),
            20,
            f32::MIN,
            Some(3),
            None,
        );
        let mut want = all;
        want.sort_by(compare_hits);
        assert_eq!(got, want);
        assert!(got.iter().all(|h| h.file_id != 3));
    }

    #[test]
    fn query_length_does_not_need_to_be_unit() {
        let mut rng = Rng(11);
        let (store, _) = fill(&mut rng, 100, 32);
        let q = rng.unit_vector(32);
        let big: Vec<f32> = q.iter().map(|x| x * 50.0).collect();
        let a = store.search(&q, 5, f32::MIN, None, None);
        let b = store.search(&big, 5, f32::MIN, None, None);
        assert_eq!(
            a.iter().map(|h| h.file_id).collect::<Vec<_>>(),
            b.iter().map(|h| h.file_id).collect::<Vec<_>>()
        );
        assert!((a[0].score - b[0].score).abs() < 1e-3);
    }

    #[test]
    fn min_score_limit_skip_and_ties() {
        let mut store = PhotoVectors::new(2);
        // Three rows with the same direction, one orthogonal, one opposite.
        for id in [30, 10, 20] {
            store.upsert(id, id, 1.0 / 127.0, &[127, 0]).unwrap();
        }
        store.upsert(40, 40, 1.0 / 127.0, &[0, 127]).unwrap();
        store.upsert(50, 50, 1.0 / 127.0, &[-127, 0]).unwrap();
        let q = [1.0, 0.0];
        let ids = |hits: Vec<Hit>| hits.into_iter().map(|h| h.file_id).collect::<Vec<_>>();
        assert_eq!(ids(store.search(&q, 10, 0.5, None, None)), [10, 20, 30]);
        assert_eq!(ids(store.search(&q, 2, 0.5, None, None)), [10, 20]);
        assert_eq!(ids(store.search(&q, 10, 0.5, Some(10), None)), [20, 30]);
        assert_eq!(
            ids(store.search(&q, 10, -2.0, None, None)),
            [10, 20, 30, 40, 50]
        );
        assert!(store.search(&q, 10, 1.5, None, None).is_empty());
        assert!(store.search(&q, 0, 0.0, None, None).is_empty());
        let only: HashSet<i64> = [20, 40, 50].into_iter().collect();
        assert_eq!(
            ids(store.search(&q, 10, -2.0, None, Some(&only))),
            [20, 40, 50]
        );
        assert_eq!(ids(store.search(&q, 1, -2.0, None, Some(&only))), [20]);
        assert_eq!(
            ids(store.search(&q, 10, -2.0, Some(20), Some(&only))),
            [40, 50]
        );
        let top = store.search(&q, 1, 0.0, None, None)[0];
        assert_eq!((top.file_id, top.seq), (10, 10));
        assert!((top.score - 1.0).abs() < 1e-3);
    }

    #[test]
    fn wrong_lengths_are_refused() {
        let mut store = PhotoVectors::new(4);
        assert_eq!(
            store.upsert(1, 1, 1.0, &[1, 2, 3]),
            Err(WrongLength {
                expected: 4,
                got: 3
            })
        );
        assert!(store.is_empty());
        store.upsert(1, 1, 1.0, &[1, 2, 3, 4]).unwrap();
        assert!(
            store
                .search(&[1.0, 0.0], 5, f32::MIN, None, None)
                .is_empty()
        );
        assert!(store.search(&[], 5, f32::MIN, None, None).is_empty());
        assert!(store.search(&[0.0; 4], 5, f32::MIN, None, None).is_empty());
        assert!(
            store
                .search(&[f32::NAN, 0.0, 0.0, 1.0], 5, f32::MIN, None, None)
                .is_empty()
        );
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn large_dimensions_cannot_overflow() {
        let dim = 4096;
        let mut store = PhotoVectors::new(dim);
        store.upsert(1, 1, 1.0 / 127.0, &vec![127; dim]).unwrap();
        let hits = store.search(&vec![1.0; dim], 1, f32::MIN, None, None);
        // Every number is the same, so the score is the largest it can be.
        assert!(hits[0].score > 0.0);
    }

    #[test]
    fn random_changes_match_a_simple_model() {
        let mut rng = Rng(42);
        let dim = 8;
        let mut store = PhotoVectors::new(dim);
        let mut model: HashMap<i64, (i64, f32, Vec<i8>)> = HashMap::new();
        let mut seq = 0;
        let mut top_seq = 0;
        for _ in 0..3000 {
            let id = (rng.next() % 60) as i64;
            if rng.next().is_multiple_of(3) {
                assert_eq!(store.remove(id), model.remove(&id).is_some());
            } else {
                seq += 1;
                top_seq = seq;
                let v = rng.unit_vector(dim);
                let (scale, q) = quantize(&v);
                store.upsert(id, seq, scale, &q).unwrap();
                model.insert(id, (seq, scale, q));
            }
            assert_eq!(store.len(), model.len());
            assert_eq!(store.last_seq(), top_seq);
        }
        for (id, (s, _, _)) in &model {
            assert_eq!(store.seq_of(*id), Some(*s));
        }
        // Every row can still be found, and with its own data.
        let q = rng.unit_vector(dim);
        let hits = store.search(&q, 1000, f32::MIN, None, None);
        assert_eq!(hits.len(), model.len());
        for hit in hits {
            let (s, scale, values) = &model[&hit.file_id];
            assert_eq!(hit.seq, *s);
            let want: f32 = values
                .iter()
                .zip(&q)
                .map(|(&a, &b)| f32::from(a) * b)
                .sum::<f32>()
                * scale;
            assert!((hit.score - want).abs() < 1e-3);
        }
        store.clear();
        assert!(store.is_empty());
        assert_eq!(store.last_seq(), 0);
    }

    #[test]
    #[ignore = "a measurement: run with --release -- --ignored --nocapture"]
    fn timing_of_100000_vectors() {
        let mut rng = Rng(5);
        let dim = 768;
        let mut store = PhotoVectors::new(dim);
        let template = rng.unit_vector(dim);
        for i in 0..100_000i64 {
            // Cheap to build: rotate and flip a template instead of making a new vector.
            let (scale, mut q) = quantize(&template);
            q.rotate_left((i as usize) % dim);
            if i % 2 == 0 {
                q.iter_mut().for_each(|v| *v = -*v);
            }
            store.upsert(i, i, scale, &q).unwrap();
        }
        let query = rng.unit_vector(dim);
        let mut times = Vec::new();
        for _ in 0..30 {
            let start = std::time::Instant::now();
            let hits = store.search(&query, 24, 0.0, None, None);
            times.push(start.elapsed());
            std::hint::black_box(hits);
        }
        times.sort();
        println!(
            "100000 x {dim}: min {:?}, median {:?}, max {:?}",
            times[0],
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
}
