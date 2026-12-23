//! The background job queue. Work is kept in the `jobs` table, so a crash loses nothing.
//! See "Jobs" in `docs/ENGINE.md`.

mod limit;
mod speed;
mod store;
mod worker;

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::Transaction;

use crate::check;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::files::FileEntry;
use crate::jobs::JobKind;
use crate::settings;
use crate::user_settings::Battery;
pub use limit::{IndexState, MEGABYTE, MIN_LIMIT_MB, bytes_for_mb};
use speed::Meters;
pub use worker::Worker;

/// How long a job waits for the scanner to see where its file went.
/// How long a job waits before it tries again to write to a full disk.
const FULL_DISK_WAIT: i64 = 30;
const PAUSED_KEY: &str = "indexing_paused";
/// How often the power state is looked at again while work is held back by it.
pub(super) const POWER_CHECK_EVERY: Duration = Duration::from_secs(10);
/// How often the size of the index is looked at again while work is held at its limit.
/// Space can come back when a folder is removed, which wakes the worker anyway.
pub(super) const INDEX_CHECK_EVERY: Duration = Duration::from_secs(10);

/// A job that a handler is asked to do.
#[derive(Debug, Clone)]
pub struct ClaimedJob {
    pub id: i64,
    pub kind: JobKind,
    pub file: FileEntry,
    /// How many times this job has been started, including this run. 1 on the first try.
    pub attempts: u32,
    generation: i64,
}

/// Writes the results of one job. It runs inside the transaction that deletes the job.
pub type SaveFn = Box<dyn FnOnce(&Transaction<'_>) -> Result<()> + Send>;

/// Why a job failed. Messages must not contain file contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    /// Worth trying again later.
    Temporary(String),
    /// Trying again would not help.
    Permanent(String),
    /// The handler saved its progress and stopped early, to let other work run. The job
    /// is queued again at once with no attempts counted, and it is not a failure. Return it
    /// only after something was saved.
    Unfinished,
    /// The engine is stopping and the handler gave up. The job is queued again at once
    /// and its attempt is not counted.
    Stopped,
}

/// Set when the engine is stopping. A handler with slow work looks at it, and gives up
/// with `JobError::Stopped`.
#[derive(Debug, Clone, Default)]
pub struct Stopping(Arc<AtomicBool>);

impl Stopping {
    pub fn set(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

pub trait JobHandler: Send + Sync {
    fn kind(&self) -> JobKind;

    /// The most jobs of untried files that `run` is given at once.
    fn max_batch(&self) -> usize {
        1
    }

    /// One result per job, in the same order. Runs outside any transaction, so slow work
    /// does not block the database. The `SaveFn` writes the results.
    fn run(&self, jobs: &[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>>;

    /// False while the handler cannot work, such as when its model is missing. Its jobs
    /// are then not claimed, and they count as blocked rather than waiting.
    fn ready(&self) -> bool {
        true
    }

    /// Called by the worker when nothing is due, or the queue is paused, so that a
    /// handler can free memory. `idle_for` is how long since this handler last ran, or
    /// `Duration::MAX` while the queue is paused. Returns how long until it wants to be
    /// called again, or None if it has nothing to free.
    fn idle(&self, _idle_for: Duration) -> Option<Duration> {
        None
    }
}

pub trait PowerSource: Send + Sync {
    fn on_battery(&self) -> bool;
}

/// Unix time in seconds. A trait so that tests control time.
pub trait Clock: Send + Sync {
    fn now(&self) -> i64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueStatus {
    /// Queued and never tried.
    pub waiting: u64,
    /// Queued after a failure.
    pub retrying: u64,
    pub running: u64,
    pub failed: u64,
    /// Queued jobs of kinds that are not ready. They are not in `waiting` or `retrying`.
    pub blocked: u64,
    /// Queued meaning (passage embedding) jobs, blocked ones included. They are not in the
    /// counts above, so they never make the text files left wrong.
    pub waiting_meaning: u64,
    /// Meaning jobs that failed. Not counted in `failed`, which is about files that cannot be read.
    pub failed_meaning: u64,
    /// Queued image jobs, blocked ones included.
    pub waiting_images: u64,
    /// Queued jobs that read text from pictures, blocked ones included. Like meaning, they
    /// are not in the counts above.
    pub waiting_image_text: u64,
    /// Queued jobs that read scanned PDF pages by OCR, blocked ones included. They are not in
    /// the counts above, and they depend on the contents setting, not on photos.
    pub waiting_scanned_pdf: u64,
    pub paused: bool,
    pub on_battery: bool,
    /// The last work could not be saved because there was no room.
    pub disk_full: bool,
    /// The size of the index against its limit. While `full`, every kind counts as blocked.
    pub index: IndexState,
}

/// What the user's settings allow the worker to do. Kinds that are switched off stay queued
/// and are not counted as work left.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Gates {
    pub disabled: Vec<JobKind>,
    pub battery: Battery,
}

/// Progress of one kind of job, for `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// Jobs that have finished a try since the engine started.
    pub done: u64,
    /// Queued or running now, not counting jobs that are blocked or switched off.
    pub left: u64,
    /// None until the speed is known, and while paused, held back or with nothing left.
    pub seconds_left: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedJob {
    pub file_id: i64,
    pub path: String,
    pub kind: JobKind,
    pub attempts: u32,
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// A batch of `jobs` jobs was run and took `took`.
    Ran {
        jobs: usize,
        took: Duration,
    },
    /// Nothing is due. `next_due` is when the next job becomes due, if any is waiting.
    Idle {
        next_due: Option<i64>,
    },
    Paused,
}

/// Remembers the answer of the power source for a few seconds.
struct PowerCache {
    source: Arc<dyn PowerSource>,
    last: Mutex<Option<(Instant, bool)>>,
}

impl PowerCache {
    fn on_battery(&self) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, value)) = *last
            && at.elapsed() < POWER_CHECK_EVERY
        {
            return value;
        }
        let value = self.source.on_battery();
        *last = Some((Instant::now(), value));
        value
    }
}

pub struct Queue {
    db: Arc<Database>,
    handlers: Vec<Arc<dyn JobHandler>>,
    power: PowerCache,
    clock: Arc<dyn Clock>,
    paused: AtomicBool,
    /// Only one batch runs at a time.
    run_lock: Mutex<()>,
    /// Set when saving the outcome of a batch failed. Jobs may then be stuck as running.
    needs_recovery: AtomicBool,
    signal: worker::Signal,
    /// When each kind last ran a batch. Used for the idle hooks.
    last_run: Mutex<HashMap<JobKind, Instant>>,
    gates: Mutex<Gates>,
    speeds: Mutex<Meters>,
    /// Set by `keep_jobs_of_missing_files`.
    keep_missing: AtomicBool,
    disk_full: AtomicBool,
    /// The size limit in bytes, None for no limit.
    index_limit: Mutex<Option<u64>>,
    /// True while work that adds data is held at the limit. Set by `refresh_index`.
    index_full: Mutex<bool>,
}

impl Queue {
    /// Puts jobs left running by an earlier engine back in the queue.
    pub fn new(
        db: Arc<Database>,
        handlers: Vec<Arc<dyn JobHandler>>,
        power: Arc<dyn PowerSource>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        for (i, handler) in handlers.iter().enumerate() {
            if handlers[..i].iter().any(|h| h.kind() == handler.kind()) {
                return Err(Error::invalid("two handlers for the same job kind"));
            }
        }
        let paused = parse_paused(settings::get(&db.reader()?, PAUSED_KEY)?.as_deref());
        let queue = Self {
            db,
            handlers,
            power: PowerCache {
                source: power,
                last: Mutex::new(None),
            },
            clock,
            paused: AtomicBool::new(paused),
            run_lock: Mutex::new(()),
            needs_recovery: AtomicBool::new(false),
            signal: worker::Signal::default(),
            last_run: Mutex::new(HashMap::new()),
            gates: Mutex::new(Gates::default()),
            speeds: Mutex::new(Meters::default()),
            keep_missing: AtomicBool::new(false),
            disk_full: AtomicBool::new(false),
            index_limit: Mutex::new(None),
            index_full: Mutex::new(false),
        };
        queue.recover()?;
        Ok(queue)
    }

    /// Makes a job whose file is not at its path wait, whatever its run found. The file
    /// may have been renamed before the scanner saw it, and then the job must run again
    /// under the new name. The scanner removes the job of a file that is really gone.
    pub fn keep_jobs_of_missing_files(&self) {
        self.keep_missing.store(true, Ordering::Release);
    }

    fn is_waiting_for_scan(&self, job: &ClaimedJob) -> bool {
        // Embed jobs read the database only.
        self.keep_missing.load(Ordering::Acquire)
            && job.kind != JobKind::Embed
            && std::fs::symlink_metadata(&job.file.path).is_err_and(|e| {
                matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                )
            })
    }

    fn recover(&self) -> Result<()> {
        let now = self.clock.now();
        if self.disk_full.load(Ordering::Acquire) {
            // The jobs stopped for lack of room, which is not their fault.
            self.db
                .write(|tx| store::release_running(tx, now + FULL_DISK_WAIT))?;
        } else {
            self.db.write(|tx| store::recover(tx, now))?;
        }
        Ok(())
    }

    /// Kinds whose handler is ready to run jobs and that are switched on. None while the
    /// index is held at its limit.
    fn ready_kinds(&self) -> Vec<JobKind> {
        if self.index_held() {
            return Vec::new();
        }
        let disabled = self.gates().disabled;
        self.handlers
            .iter()
            .filter(|h| h.ready() && !disabled.contains(&h.kind()))
            .map(|h| h.kind())
            .collect()
    }

    /// Kinds whose jobs wait: the handler is not ready, the kind is switched off, or the
    /// index is held at its limit, which holds every kind.
    fn not_ready_kinds(&self) -> Vec<JobKind> {
        if self.index_held() {
            return self.handlers.iter().map(|h| h.kind()).collect();
        }
        let disabled = self.gates().disabled;
        self.handlers
            .iter()
            .filter(|h| !h.ready() || disabled.contains(&h.kind()))
            .map(|h| h.kind())
            .collect()
    }

    /// Sets the size limit of the index in bytes, or None for no limit, and says at once
    /// whether work is held. Work held by an earlier limit goes on when this lets it.
    pub fn set_index_limit(&self, limit: Option<u64>) -> Result<IndexState> {
        *self
            .index_limit
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = limit;
        self.refresh_index()
    }

    /// Reads the size of the index and updates whether work is held. Wakes the worker when
    /// that changes. Costs three pragmas and one read-only connection.
    pub fn refresh_index(&self) -> Result<IndexState> {
        let bytes = limit::bytes_in_use(&self.db.reader()?)?;
        let limit = *self
            .index_limit
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut full = self
            .index_full
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now_full = limit::is_full(bytes, limit, *full);
        let changed = now_full != *full;
        *full = now_full;
        drop(full);
        if changed {
            self.wake();
        }
        Ok(IndexState {
            bytes,
            limit,
            full: now_full,
        })
    }

    fn index_limit_set(&self) -> bool {
        self.index_limit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// True while work that adds data is held at the index limit, as last measured.
    pub fn index_held(&self) -> bool {
        *self
            .index_full
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn gates(&self) -> Gates {
        self.gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Sets which kinds may run and what happens on battery. Takes effect at once.
    pub fn set_gates(&self, disabled: Vec<JobKind>, battery: Battery) {
        *self.gates.lock().unwrap_or_else(PoisonError::into_inner) = Gates { disabled, battery };
        self.wake();
    }

    /// True while the power is on battery and the setting is to pause then.
    pub fn held_by_battery(&self) -> bool {
        self.gates().battery == Battery::Pause && self.power.on_battery()
    }

    pub fn battery(&self) -> Battery {
        self.gates().battery
    }

    fn handler(&self, kind: JobKind) -> Option<&Arc<dyn JobHandler>> {
        self.handlers.iter().find(|h| h.kind() == kind)
    }

    /// Claims one batch, runs it and saves the outcome of each job.
    pub fn run_once(&self) -> Result<Step> {
        let full = check::full_disks();
        let step = self.step(full);
        if check::full_disks() != full {
            self.disk_full.store(true, Ordering::Release);
        } else if matches!(step, Ok(Step::Ran { .. })) {
            self.disk_full.store(false, Ordering::Release);
        }
        step
    }

    /// `full` is the count of writes that found no room, from before this step.
    fn step(&self, full: u64) -> Result<Step> {
        let _running = self.run_lock.lock().unwrap_or_else(PoisonError::into_inner);
        if self.needs_recovery.load(Ordering::Acquire) {
            self.recover()?;
            self.needs_recovery.store(false, Ordering::Release);
        }
        if self.is_paused() || self.held_by_battery() {
            return Ok(Step::Paused);
        }
        // Checked before anything is claimed, so a batch may pass the limit by its own size.
        // With no limit and nothing held there is nothing to check, so no connection is opened.
        if self.index_limit_set() || self.index_held() {
            self.refresh_index()?;
        }
        let kinds = self.ready_kinds();
        if kinds.is_empty() {
            return Ok(Step::Idle { next_due: None });
        }
        let now = self.clock.now();
        let batch = self.db.write(|tx| {
            store::claim(tx, now, &kinds, |kind| {
                self.handler(kind).map_or(1, |h| h.max_batch())
            })
        })?;
        if batch.is_empty() {
            let next_due = store::next_due(&self.db.reader()?, &kinds)?;
            return Ok(Step::Idle { next_due });
        }
        let started = Instant::now();
        let results = self.run_handler(&batch);
        self.note_run(batch[0].kind);
        // Jobs that stopped early are not finished, so they do not count as done.
        let finished = results
            .iter()
            .filter(|r| !matches!(r, Err(JobError::Unfinished | JobError::Stopped)))
            .count();
        for (job, result) in batch.iter().zip(results) {
            if let Err(e) = self.finish(job, result, full) {
                if check::full_disks() != full {
                    self.disk_full.store(true, Ordering::Release);
                }
                self.needs_recovery.store(true, Ordering::Release);
                return Err(e);
            }
        }
        let took = started.elapsed();
        {
            let mut speeds = self.speeds.lock().unwrap_or_else(PoisonError::into_inner);
            match u64::try_from(finished) {
                Ok(jobs) if jobs > 0 => speeds.record(batch[0].kind, jobs, took),
                _ => speeds.record_time(batch[0].kind, took),
            }
        }
        Ok(Step::Ran {
            jobs: batch.len(),
            took,
        })
    }

    /// Adds the time the worker rested after a batch, so the speed is the wall-clock one.
    pub(super) fn add_rest(&self, rest: Duration) {
        self.speeds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .add_rest(rest);
    }

    fn note_run(&self, kind: JobKind) {
        let mut last = self.last_run.lock().unwrap_or_else(PoisonError::into_inner);
        last.insert(kind, Instant::now());
    }

    /// Asks every handler whether it wants to be called again, and returns the earliest
    /// time it gives. A panicking handler is ignored.
    pub(super) fn idle_hooks(&self) -> Option<Duration> {
        let paused = self.is_paused();
        let now = Instant::now();
        let last = self
            .last_run
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        self.handlers
            .iter()
            .filter_map(|h| {
                let idle_for = match (paused, last.get(&h.kind())) {
                    (true, _) => Duration::MAX,
                    (false, Some(at)) => now.saturating_duration_since(*at),
                    (false, None) => Duration::ZERO,
                };
                catch_unwind(AssertUnwindSafe(|| h.idle(idle_for)))
                    .ok()
                    .flatten()
            })
            .min()
    }

    /// Runs the handler. A panic, or the wrong number of results, makes every job in the
    /// batch a temporary failure, so each is then tried alone.
    fn run_handler(&self, batch: &[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>> {
        let failure = |why: &str| -> Vec<std::result::Result<SaveFn, JobError>> {
            batch
                .iter()
                .map(|_| Err(JobError::Temporary(why.to_string())))
                .collect()
        };
        let Some(handler) = self.handler(batch[0].kind) else {
            return failure("no handler for this kind of job");
        };
        match catch_unwind(AssertUnwindSafe(|| handler.run(batch))) {
            Ok(results) if results.len() == batch.len() => results,
            Ok(_) => failure("the handler returned the wrong number of results"),
            Err(_) => failure("the handler panicked"),
        }
    }

    fn finish(
        &self,
        job: &ClaimedJob,
        result: std::result::Result<SaveFn, JobError>,
        full: u64,
    ) -> Result<()> {
        let now = self.clock.now();
        if self.is_waiting_for_scan(job) {
            return self.db.write(|tx| store::release_missing(tx, job, now));
        }
        match result {
            Err(JobError::Temporary(_)) if check::full_disks() != full => self
                .db
                .write(|tx| store::release(tx, job, now + FULL_DISK_WAIT)),
            Ok(save) => self.save(job, save, full),
            Err(JobError::Temporary(message)) => self.fail(job, false, &message),
            Err(JobError::Permanent(message)) => self.fail(job, true, &message),
            Err(JobError::Unfinished) => self.db.write(|tx| store::unfinished(tx, job)),
            Err(JobError::Stopped) => self.db.write(|tx| store::release(tx, job, 0)),
        }
    }

    /// Saves the results and deletes the job in one transaction, if the job is still
    /// the one that was claimed. Otherwise the results are dropped.
    fn save(&self, job: &ClaimedJob, save: SaveFn, full: u64) -> Result<()> {
        let mut save_error = None;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            self.db.write(|tx| {
                if !store::is_current(tx, job)? {
                    return Ok(());
                }
                if let Err(e) = save(tx) {
                    save_error = Some(e.to_string());
                    return Err(e);
                }
                store::delete(tx, job.id)
            })
        }));
        match outcome {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => match save_error {
                Some(_) if check::full_disks() != full => {
                    let until = self.clock.now() + FULL_DISK_WAIT;
                    self.db.write(|tx| store::release(tx, job, until))
                }
                // The transaction was rolled back, so none of the partial writes remain.
                Some(why) => self.fail(job, false, &format!("could not save the result: {why}")),
                None => Err(e),
            },
            Err(_) => self.fail(job, false, "saving the result panicked"),
        }
    }

    fn fail(&self, job: &ClaimedJob, permanent: bool, message: &str) -> Result<()> {
        let now = self.clock.now();
        self.db
            .write(|tx| store::mark_failed(tx, job, permanent, now, message))
    }

    /// Starts the worker thread. Call `wake` after queuing work.
    pub fn start(self: &Arc<Self>) -> Result<Worker> {
        Worker::start(self)
    }

    /// Tells the worker that there may be new work.
    pub fn wake(&self) {
        self.signal.wake();
    }

    /// Stops claiming new batches. The batch that is running finishes first.
    pub fn pause(&self) -> Result<()> {
        self.set_paused(true)
    }

    pub fn resume(&self) -> Result<()> {
        self.set_paused(false)
    }

    fn set_paused(&self, paused: bool) -> Result<()> {
        let value = if paused { "1" } else { "0" };
        self.db.write(|tx| settings::set(tx, PAUSED_KEY, value))?;
        self.paused.store(paused, Ordering::Release);
        self.wake();
        Ok(())
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn status(&self) -> Result<QueueStatus> {
        let index = self.refresh_index()?;
        let mut status = store::counts(&self.db.reader()?, &self.not_ready_kinds())?;
        status.paused = self.is_paused();
        status.on_battery = self.power.on_battery();
        status.disk_full = self.disk_full.load(Ordering::Acquire);
        status.index = index;
        Ok(status)
    }

    /// Progress of one kind of job. The time left comes from the speed measured so far.
    pub fn progress(&self, kind: JobKind) -> Result<Progress> {
        let runnable = self.ready_kinds().contains(&kind);
        let left = if runnable {
            store::left(&self.db.reader()?, kind)?
        } else {
            0
        };
        let speeds = self.speeds.lock().unwrap_or_else(PoisonError::into_inner);
        let held = self.is_paused() || self.held_by_battery();
        let seconds_left = if !runnable || held {
            None
        } else {
            speeds.seconds_for(kind, left)
        };
        Ok(Progress {
            done: speeds.finished(kind),
            left,
            seconds_left,
        })
    }

    pub fn failures(&self, limit: usize) -> Result<Vec<FailedJob>> {
        store::failures(&self.db.reader()?, limit)
    }

    /// Queues every failed job again with a fresh count of attempts.
    pub fn retry_failed(&self) -> Result<u64> {
        let n = self.db.write(store::retry_failed)?;
        self.wake();
        Ok(n)
    }
}

/// True if the job is still the one that was claimed, and was not queued again or removed
/// since. A handler that saves a result in its own transaction calls this in that
/// transaction, so the result is dropped if the job no longer stands.
pub fn is_current(tx: &Transaction<'_>, job: &ClaimedJob) -> Result<bool> {
    store::is_current(tx, job)
}

fn parse_paused(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    use super::store::{retry_delay, trim_error};
    use super::worker::rest_time;

    #[test]
    fn retry_delays_follow_the_design() {
        assert_eq!(retry_delay(1), Some(10));
        assert_eq!(retry_delay(2), Some(60));
        assert_eq!(retry_delay(3), Some(600));
        assert_eq!(retry_delay(4), None);
        assert_eq!(retry_delay(9), None);
    }

    #[test]
    fn errors_are_trimmed_on_a_character_boundary() {
        let long = "é".repeat(1000);
        let trimmed = trim_error(&long);
        assert_eq!(trimmed.chars().count(), 300);
        assert_eq!(trim_error("short"), "short");
    }

    #[test]
    fn rest_is_three_times_the_work_up_to_thirty_seconds() {
        assert_eq!(rest_time(Duration::from_secs(2)), Duration::from_secs(6));
        assert_eq!(rest_time(Duration::ZERO), Duration::ZERO);
        assert_eq!(rest_time(Duration::from_secs(11)), Duration::from_secs(30));
    }

    #[test]
    fn power_is_checked_at_most_every_ten_seconds() {
        struct Counting(AtomicU32);
        impl PowerSource for Counting {
            fn on_battery(&self) -> bool {
                self.0.fetch_add(1, Ordering::SeqCst);
                true
            }
        }
        let source = Arc::new(Counting(AtomicU32::new(0)));
        let cache = PowerCache {
            source: source.clone(),
            last: Mutex::new(None),
        };
        assert!(cache.on_battery());
        assert!(cache.on_battery());
        assert_eq!(source.0.load(Ordering::SeqCst), 1);
        // An answer older than the limit is asked for again.
        *cache.last.lock().unwrap() = Some((Instant::now() - POWER_CHECK_EVERY, true));
        assert!(cache.on_battery());
        assert_eq!(source.0.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn paused_setting_values() {
        assert!(!parse_paused(None));
        assert!(!parse_paused(Some("0")));
        assert!(parse_paused(Some("1")));
    }
}
