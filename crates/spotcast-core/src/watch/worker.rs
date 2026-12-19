//! The watcher's thread. It does everything in order: full scans, watches, and partial
//! scans after events. No lock is held while it scans.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::backend::{WatchBackend, WatchEvent, WatchFailure};
use super::pending::{Hot, Pending};
use super::{WatchOptions, WatchStatus};
use crate::db::Database;
use crate::error::Result;
use crate::files::FileKind;
use crate::folders::{self, Folder, FolderState};
use crate::scan::{ScanOutcome, ScanReport, Scanner};

/// More dirty folders than this are not worth listing one by one.
const MAX_DIRTY_FOLDERS: usize = 2_000;
/// Most events waiting in the queue. Past this they are dropped, and a full scan
/// follows.
pub(super) const MAX_QUEUED: usize = 200_000;
/// Most rounds of "place watches, then scan the new folders" in one go.
const MAX_SETTLE_PASSES: usize = 50;
const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const LAST_BACKOFF: Duration = Duration::from_secs(60);

pub(super) enum Msg {
    Event(WatchEvent),
    FoldersChanged,
    Rescan,
    Stop,
}

/// What the handle and the thread share.
pub(super) struct Shared {
    pub cancel: AtomicBool,
    pub status: Mutex<WatchStatus>,
    pub queued: AtomicUsize,
    pub overflow: AtomicBool,
}

impl Shared {
    pub fn new() -> Self {
        Self {
            cancel: AtomicBool::new(false),
            status: Mutex::new(WatchStatus::default()),
            queued: AtomicUsize::new(0),
            overflow: AtomicBool::new(false),
        }
    }
}

#[derive(Default)]
struct Backoff {
    current: Option<Duration>,
    retry_at: Option<Instant>,
}

impl Backoff {
    fn failed(&mut self, now: Instant) -> Duration {
        let wait = self
            .current
            .map_or(FIRST_BACKOFF, |d| (d * 2).min(LAST_BACKOFF));
        self.current = Some(wait);
        self.retry_at = Some(now + wait);
        wait
    }

    fn succeeded(&mut self) {
        *self = Self::default();
    }

    fn waiting(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|at| now < at)
    }
}

pub(super) struct Worker {
    pub db: Arc<Database>,
    pub scanner: Arc<Scanner>,
    pub on_scan: Arc<dyn Fn(&ScanReport) + Send + Sync>,
    pub options: WatchOptions,
    pub backend: Box<dyn WatchBackend>,
    pub rx: Receiver<Msg>,
    pub shared: Arc<Shared>,
    pub watched: BTreeSet<PathBuf>,
    pub pending: Pending,
    pub hot: Hot,
    pub full_needed: bool,
    pub folders_dirty: bool,
    pub need_sync: bool,
    pub limit_blocked: bool,
    pub scanned: HashSet<i64>,
    pub next_full: Instant,
    pub next_retry: Instant,
    backoff: Backoff,
    scan_problem: Option<String>,
    limit_problem: Option<String>,
    unwatched: u64,
}

impl Worker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        on_scan: Arc<dyn Fn(&ScanReport) + Send + Sync>,
        options: WatchOptions,
        backend: Box<dyn WatchBackend>,
        rx: Receiver<Msg>,
        shared: Arc<Shared>,
    ) -> Self {
        let now = Instant::now();
        Self {
            db,
            scanner,
            on_scan,
            next_full: now + options.rescan_every,
            next_retry: now + options.retry_unavailable,
            options,
            backend,
            rx,
            shared,
            watched: BTreeSet::new(),
            pending: Pending::default(),
            hot: Hot::default(),
            full_needed: true,
            folders_dirty: false,
            need_sync: false,
            limit_blocked: false,
            scanned: HashSet::new(),
            backoff: Backoff::default(),
            scan_problem: None,
            limit_problem: None,
            unwatched: 0,
        }
    }

    pub fn run(mut self) {
        while !self.stopping() {
            let now = Instant::now();
            let wait = self.next_deadline(now).saturating_duration_since(now);
            match self.rx.recv_timeout(wait) {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            while let Ok(msg) = self.rx.try_recv() {
                self.handle(msg);
            }
            if self.shared.overflow.swap(false, Ordering::Relaxed) {
                self.need_full_scan();
            }
            if !self.stopping() {
                self.step();
            }
        }
    }

    fn stopping(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Event(event) => {
                self.shared.queued.fetch_sub(1, Ordering::Relaxed);
                self.handle_event(event);
            }
            Msg::FoldersChanged => self.folders_dirty = true,
            Msg::Rescan => self.full_needed = true,
            Msg::Stop => self.shared.cancel.store(true, Ordering::Relaxed),
        }
    }

    fn handle_event(&mut self, event: WatchEvent) {
        match event {
            WatchEvent::Changed(path) => self.add_dirty(path),
            WatchEvent::Gone(path) => {
                let path = normalise(&path);
                if self.forget(&path) {
                    self.need_sync = true;
                }
                self.add_dirty(path);
            }
            WatchEvent::Overflow => self.need_full_scan(),
        }
    }

    fn add_dirty(&mut self, path: PathBuf) {
        if self.full_needed {
            // Everything will be scanned anyway.
            return;
        }
        if !self.pending.add(normalise(&path), Instant::now()) {
            self.need_full_scan();
        }
    }

    fn need_full_scan(&mut self) {
        self.full_needed = true;
        self.pending.clear();
    }

    /// Stops watching the path and everything below it. True if any watch was removed.
    fn forget(&mut self, path: &Path) -> bool {
        let doomed: Vec<PathBuf> = self
            .watched
            .range(path.to_path_buf()..)
            .take_while(|p| p.starts_with(path))
            .cloned()
            .collect();
        for p in &doomed {
            self.backend.unwatch(p);
            self.watched.remove(p);
        }
        !doomed.is_empty()
    }

    fn next_deadline(&self, now: Instant) -> Instant {
        let mut at = self.next_full.min(self.next_retry);
        if self.full_needed || self.folders_dirty {
            at = now;
        }
        let flush = self
            .pending
            .due_at(self.options.quiet, self.options.max_delay);
        at = [flush, self.hot.next_release()]
            .into_iter()
            .flatten()
            .fold(at, Instant::min);
        match self.backoff.retry_at {
            Some(retry) => at.max(retry),
            None => at,
        }
    }

    fn step(&mut self) {
        let now = Instant::now();
        if self.backoff.waiting(now) {
            return;
        }
        match self.cycles(now) {
            Ok(()) => {
                self.backoff.succeeded();
                self.scan_problem = None;
                self.publish(false);
            }
            Err(err) => self.fail(&err.to_string(), now),
        }
    }

    fn cycles(&mut self, now: Instant) -> Result<()> {
        if self.full_needed || now >= self.next_full {
            return self.full_cycle();
        }
        if self.folders_dirty {
            self.folders_cycle()?;
        }
        let flush_due = self
            .pending
            .due_at(self.options.quiet, self.options.max_delay)
            .is_some_and(|at| at <= now)
            || self.hot.next_release().is_some_and(|at| at <= now);
        if flush_due {
            self.flush_cycle(now)?;
        }
        if now >= self.next_retry {
            self.retry_cycle()?;
        }
        Ok(())
    }

    /// A scan failed, for example because the database was busy. Try everything again
    /// after a wait that grows.
    fn fail(&mut self, reason: &str, now: Instant) {
        if self.stopping() {
            return;
        }
        let wait = self.backoff.failed(now);
        self.scan_problem = Some(format!(
            "Scanning failed ({reason}). Trying again in {} seconds.",
            wait.as_secs()
        ));
        self.need_full_scan();
        self.publish(false);
    }

    fn full_cycle(&mut self) -> Result<()> {
        self.full_needed = false;
        self.limit_blocked = false;
        self.pending.clear();
        let folders = self.list_folders()?;
        self.scan_each(&folders)?;
        self.scanned = folders.iter().map(|f| f.id).collect();
        let now = Instant::now();
        self.next_full = now + self.options.rescan_every;
        self.next_retry = now + self.options.retry_unavailable;
        self.sync_and_settle(true)
    }

    /// A folder was added or removed.
    fn folders_cycle(&mut self) -> Result<()> {
        self.folders_dirty = false;
        let folders = self.list_folders()?;
        let present: HashSet<i64> = folders.iter().map(|f| f.id).collect();
        self.scanned.retain(|id| present.contains(id));
        let new: Vec<Folder> = folders
            .into_iter()
            .filter(|f| !self.scanned.contains(&f.id))
            .collect();
        self.scan_each(&new)?;
        self.scanned.extend(new.iter().map(|f| f.id));
        self.sync_and_settle(true)
    }

    fn flush_cycle(&mut self, now: Instant) -> Result<()> {
        let dirty = self.pending.take();
        let paths: Vec<PathBuf> = self.hot.decide(now, dirty).into_iter().collect();
        let folders: HashSet<&Path> = paths.iter().filter_map(|p| p.parent()).collect();
        let count = folders.len();
        if count > MAX_DIRTY_FOLDERS {
            self.need_full_scan();
            return Ok(());
        }
        self.scan_dirty(&paths, count)?;
        self.sync_and_settle(false)
    }

    /// Looks again at folders that were unavailable or read as empty.
    fn retry_cycle(&mut self) -> Result<()> {
        self.next_retry = Instant::now() + self.options.retry_unavailable;
        let waiting: Vec<Folder> = self
            .list_folders()?
            .into_iter()
            .filter(|f| matches!(f.state, FolderState::Unavailable | FolderState::Emptied))
            .collect();
        if waiting.is_empty() {
            return Ok(());
        }
        self.scan_each(&waiting)?;
        self.sync_and_settle(true)
    }

    fn list_folders(&self) -> Result<Vec<Folder>> {
        folders::list(&self.db.reader()?)
    }

    fn scan_each(&mut self, folders: &[Folder]) -> Result<()> {
        for folder in folders {
            if self.stopping() {
                break;
            }
            self.publish(true);
            let report = self
                .scanner
                .scan_folder(folder, &self.options.scan, &self.shared.cancel);
            self.publish(false);
            self.after_scan(Some(folder), &report?);
        }
        Ok(())
    }

    /// Scans the folders around the dirty paths, or everything if there are too many.
    fn scan_dirty(&mut self, paths: &[PathBuf], count: usize) -> Result<()> {
        let folders = self.list_folders()?;
        if count > MAX_DIRTY_FOLDERS {
            return self.scan_each(&folders);
        }
        for folder in &folders {
            let inside: Vec<PathBuf> = paths
                .iter()
                .filter(|p| p.starts_with(&folder.path) && !self.scanner.is_excluded(p))
                .cloned()
                .collect();
            if inside.is_empty() {
                continue;
            }
            if self.stopping() {
                break;
            }
            self.publish(true);
            let report =
                self.scanner
                    .scan_paths(folder, &inside, &self.options.scan, &self.shared.cancel);
            self.publish(false);
            self.after_scan(None, &report?);
        }
        Ok(())
    }

    /// Reports a scan that changed something. `full` is set for a whole folder scan,
    /// which also tells whether the folder came back.
    fn after_scan(&mut self, full: Option<&Folder>, report: &ScanReport) {
        if report.outcome == ScanOutcome::Cancelled && !self.stopping() {
            // The folder was removed during the scan.
            self.folders_dirty = true;
        }
        if let Some(folder) = full {
            let came_back = folder.state != FolderState::Ready;
            if came_back || report.outcome != ScanOutcome::Completed {
                // A watch on a folder that was unplugged is dead, and one on a folder
                // that is back must be placed again.
                self.forget(Path::new(&folder.path));
                self.need_sync = true;
            }
        }
        if report.added + report.changed + report.moved + report.removed > 0 {
            if report.added + report.moved + report.removed > 0 {
                self.need_sync = true;
            }
            (self.on_scan)(report);
        }
    }

    /// Places watches, then scans the folders that are newly watched, until a pass finds
    /// nothing new. Changes made before a watch existed raise no event, so this closes
    /// the gap.
    fn sync_and_settle(&mut self, force: bool) -> Result<()> {
        if !force && !self.need_sync {
            return Ok(());
        }
        self.need_sync = false;
        for _ in 0..MAX_SETTLE_PASSES {
            if self.stopping() {
                break;
            }
            let new = self.sync_watches()?;
            if new.is_empty() {
                break;
            }
            let count = new.len();
            self.scan_dirty(&new, count)?;
        }
        self.publish(false);
        Ok(())
    }

    /// Makes the watches match the folders in the database. Returns the folders that
    /// are newly watched.
    fn sync_watches(&mut self) -> Result<Vec<PathBuf>> {
        let desired = self.desired_watches()?;
        let stale: Vec<PathBuf> = self.watched.difference(&desired).cloned().collect();
        for path in &stale {
            self.backend.unwatch(path);
            self.watched.remove(path);
        }
        let mut placed = Vec::new();
        if !self.limit_blocked {
            // Parents come first, because paths sort that way.
            let wanted: Vec<PathBuf> = desired.difference(&self.watched).cloned().collect();
            for path in wanted {
                match self.backend.watch(&path) {
                    Ok(()) => {
                        self.watched.insert(path.clone());
                        placed.push(path);
                    }
                    Err(WatchFailure::LimitReached) => {
                        self.limit_blocked = true;
                        break;
                    }
                    Err(_) => {}
                }
            }
        }
        self.unwatched = desired.len().saturating_sub(self.watched.len()) as u64;
        self.limit_problem = (self.limit_blocked && self.unwatched > 0)
            .then(|| limit_message(self.unwatched, self.options.rescan_every));
        Ok(placed)
    }

    /// The paths that should be watched: with one watch per folder, every indexed
    /// folder and the chosen one. Otherwise only the chosen folders.
    fn desired_watches(&self) -> Result<BTreeSet<PathBuf>> {
        let ready: Vec<Folder> = self
            .list_folders()?
            .into_iter()
            .filter(|f| f.state == FolderState::Ready)
            .collect();
        let mut desired: BTreeSet<PathBuf> = ready.iter().map(|f| PathBuf::from(&f.path)).collect();
        if self.backend.per_folder() {
            let conn = self.db.reader()?;
            let mut stmt =
                conn.prepare_cached("SELECT path FROM files WHERE folder_id = ?1 AND kind = ?2")?;
            for folder in &ready {
                let rows =
                    stmt.query_map((folder.id, FileKind::Folder), |row| row.get::<_, String>(0))?;
                for path in rows {
                    desired.insert(PathBuf::from(path?));
                }
            }
        }
        // Excluded folders are not watched, and nothing below them is.
        desired.retain(|p| !self.scanner.is_excluded(p));
        Ok(desired)
    }

    fn publish(&self, scanning: bool) {
        let mut status = self
            .shared
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        status.watched = self.watched.len() as u64;
        status.unwatched = self.unwatched;
        status.scanning = scanning;
        status.problem = self
            .scan_problem
            .clone()
            .or_else(|| self.limit_problem.clone());
    }
}

fn limit_message(unwatched: u64, rescan_every: Duration) -> String {
    let minutes = (rescan_every.as_secs() / 60).max(1);
    format!(
        "{unwatched} folders are not watched because the system limit on watches was \
         reached. Changes there are found by the periodic scan instead, which runs every \
         {minutes} minutes. The limit is fs.inotify.max_user_watches."
    )
}

/// Rebuilds a path from its parts, which drops repeated separators.
fn normalise(path: &Path) -> PathBuf {
    path.components().collect()
}
