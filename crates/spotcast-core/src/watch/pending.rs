//! Collecting changed paths, and slowing down folders that never stop changing.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Most paths kept at once. Past this, a full scan is needed instead.
const MAX_PATHS: usize = 100_000;
/// A folder dirty in this many flushes in a row is changing all the time.
const HOT_AFTER: u32 = 5;
/// A hot folder is scanned at most this often, and stays hot until it has been quiet
/// for this long.
const HOT_GAP: Duration = Duration::from_secs(10);

/// Changed paths waiting for the next scan.
#[derive(Debug, Default)]
pub(super) struct Pending {
    paths: HashSet<PathBuf>,
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Pending {
    /// Adds a path. Returns false if there are too many, so the caller must scan
    /// everything instead.
    pub fn add(&mut self, path: PathBuf, now: Instant) -> bool {
        self.first.get_or_insert(now);
        self.last = Some(now);
        if self.paths.len() >= MAX_PATHS {
            return false;
        }
        self.paths.insert(path);
        true
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// When the paths are due: after `quiet` without a change, or `max_delay` after the
    /// first one.
    pub fn due_at(&self, quiet: Duration, max_delay: Duration) -> Option<Instant> {
        let (first, last) = self.first.zip(self.last)?;
        Some((last + quiet).min(first + max_delay))
    }

    pub fn take(&mut self) -> HashSet<PathBuf> {
        let paths = std::mem::take(&mut self.paths);
        self.clear();
        paths
    }
}

#[derive(Debug)]
struct HotEntry {
    streak: u32,
    last_flush: u64,
    last_dirty: Instant,
    last_scan: Option<Instant>,
}

/// Decides which dirty paths are scanned now and which wait.
#[derive(Debug, Default)]
pub(super) struct Hot {
    entries: HashMap<PathBuf, HotEntry>,
    held: HashMap<PathBuf, (HashSet<PathBuf>, Instant)>,
    flushes: u64,
}

impl Hot {
    /// Takes the paths that are dirty at a flush and returns those to scan now. The
    /// paths of a hot folder that was scanned lately are held back until it is time.
    pub fn decide(&mut self, now: Instant, dirty: HashSet<PathBuf>) -> HashSet<PathBuf> {
        self.flushes += 1;
        let mut by_folder: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
        for path in dirty {
            by_folder.entry(folder_of(&path)).or_default().push(path);
        }
        let mut scan = HashSet::new();
        self.release_due(now, &by_folder, &mut scan);
        for (folder, paths) in by_folder {
            let throttled = self.touch(&folder, now);
            if throttled {
                let ready = self.ready_at(&folder, now);
                let held = self.held.entry(folder).or_insert((HashSet::new(), ready));
                held.0.extend(paths);
            } else {
                if let Some((held, _)) = self.held.remove(&folder) {
                    scan.extend(held);
                }
                scan.extend(paths);
                self.mark_scanned(&folder, now);
            }
        }
        self.entries
            .retain(|_, e| now.saturating_duration_since(e.last_dirty) < HOT_GAP);
        scan
    }

    /// Moves held paths that are ready into `scan`, unless the folder is dirty again
    /// now, which is dealt with as usual.
    fn release_due(
        &mut self,
        now: Instant,
        dirty_now: &HashMap<PathBuf, Vec<PathBuf>>,
        scan: &mut HashSet<PathBuf>,
    ) {
        let ready: Vec<PathBuf> = self
            .held
            .iter()
            .filter(|(folder, (_, at))| *at <= now && !dirty_now.contains_key(*folder))
            .map(|(folder, _)| folder.clone())
            .collect();
        for folder in ready {
            if let Some((paths, _)) = self.held.remove(&folder) {
                scan.extend(paths);
                self.mark_scanned(&folder, now);
            }
        }
    }

    /// Records that the folder is dirty at this flush. True if it must wait.
    fn touch(&mut self, folder: &Path, now: Instant) -> bool {
        let flush = self.flushes;
        let entry = self
            .entries
            .entry(folder.to_path_buf())
            .or_insert(HotEntry {
                streak: 0,
                last_flush: 0,
                last_dirty: now,
                last_scan: None,
            });
        let quiet = now.saturating_duration_since(entry.last_dirty) >= HOT_GAP;
        let in_a_row = entry.last_flush + 1 == flush;
        if quiet || (entry.streak < HOT_AFTER && !in_a_row) {
            entry.streak = 0;
        }
        let hot = entry.streak >= HOT_AFTER;
        entry.streak = entry.streak.saturating_add(1);
        entry.last_flush = flush;
        entry.last_dirty = now;
        hot && entry.last_scan.is_some_and(|at| now < at + HOT_GAP)
    }

    fn ready_at(&self, folder: &Path, now: Instant) -> Instant {
        self.entries
            .get(folder)
            .and_then(|e| e.last_scan)
            .map_or(now, |at| at + HOT_GAP)
    }

    fn mark_scanned(&mut self, folder: &Path, now: Instant) {
        if let Some(entry) = self.entries.get_mut(folder) {
            entry.last_scan = Some(now);
            entry.last_dirty = now;
        }
    }

    /// When the earliest held path may be scanned.
    pub fn next_release(&self) -> Option<Instant> {
        self.held.values().map(|(_, at)| *at).min()
    }
}

/// The folder that a changed path belongs to.
fn folder_of(path: &Path) -> PathBuf {
    path.parent().unwrap_or(path).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(paths: &[&str]) -> HashSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn paths_are_due_after_quiet_or_after_the_longest_wait() {
        let t0 = Instant::now();
        let mut pending = Pending::default();
        assert_eq!(pending.due_at(ms(300), ms(1000)), None);
        pending.add("/a".into(), t0);
        assert_eq!(pending.due_at(ms(300), ms(1000)), Some(t0 + ms(300)));
        // A steady stream cannot push the flush past the longest wait.
        for i in 1..20 {
            pending.add("/b".into(), t0 + ms(i * 100));
        }
        assert_eq!(pending.due_at(ms(300), ms(1000)), Some(t0 + ms(1000)));
        assert_eq!(pending.take().len(), 2);
        assert_eq!(pending.due_at(ms(300), ms(1000)), None);
    }

    #[test]
    fn duplicates_collapse_and_a_flood_is_refused() {
        let t0 = Instant::now();
        let mut pending = Pending::default();
        for _ in 0..5 {
            assert!(pending.add("/a".into(), t0));
        }
        assert_eq!(pending.take().len(), 1);
        for i in 0..MAX_PATHS {
            assert!(pending.add(format!("/d/{i}").into(), t0));
        }
        assert!(!pending.add("/one-more".into(), t0));
    }

    #[test]
    fn a_folder_that_changes_every_flush_is_slowed_down() {
        let t0 = Instant::now();
        let mut hot = Hot::default();
        let log = || set(&["/r/logs/app.log"]);
        // The first five flushes all scan it.
        for i in 0..5 {
            assert_eq!(hot.decide(t0 + ms(i * 400), log()).len(), 1, "flush {i}");
        }
        // After that it waits, and nothing else does.
        let other = set(&["/r/logs/app.log", "/r/docs/a.txt"]);
        let scan = hot.decide(t0 + ms(2400), other);
        assert_eq!(scan, set(&["/r/docs/a.txt"]));
        let ready = hot.next_release().unwrap();
        assert_eq!(ready, t0 + ms(1600) + HOT_GAP);
        // At the time it is due, the held path is scanned.
        let released = hot.decide(ready, HashSet::new());
        assert_eq!(released, set(&["/r/logs/app.log"]));
        assert!(hot.next_release().is_none());
    }

    #[test]
    fn a_hot_folder_recovers_after_ten_quiet_seconds() {
        let t0 = Instant::now();
        let mut hot = Hot::default();
        for i in 0..8 {
            hot.decide(t0 + ms(i * 400), set(&["/r/l/a.log"]));
        }
        assert!(hot.next_release().is_some());
        let later = t0 + ms(8 * 400) + HOT_GAP + ms(1);
        hot.decide(later, HashSet::new());
        assert!(hot.next_release().is_none());
        // Dirty again after the quiet time: scanned at once, and not hot.
        let quiet = later + HOT_GAP + ms(10);
        let scan = hot.decide(quiet, set(&["/r/l/a.log"]));
        assert_eq!(scan.len(), 1);
        let scan = hot.decide(quiet + ms(500), set(&["/r/l/a.log"]));
        assert_eq!(scan.len(), 1);
    }

    #[test]
    fn a_folder_that_is_dirty_now_and_then_is_never_slowed() {
        let t0 = Instant::now();
        let mut hot = Hot::default();
        for i in 0..40u64 {
            // Dirty only at every other flush.
            let dirty = if i % 2 == 0 {
                set(&["/r/a/f"])
            } else {
                set(&["/r/b/f"])
            };
            let scan = hot.decide(t0 + ms(i * 400), dirty);
            assert_eq!(scan.len(), 1, "flush {i}");
        }
        assert!(hot.next_release().is_none());
    }
}
