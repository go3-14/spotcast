//! The index size limit on the queue: held work is not claimed, is not counted as failed,
//! goes on when the limit is lifted or there is room again, and the worker does not spin.
mod queue_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use queue_common::*;
use spotcast_core::queue::{ClaimedJob, JobError, SaveFn};
use spotcast_core::{JobHandler, JobKind, Step};

/// A handler that saves one row per job and counts how often the worker asked it to
/// free memory, which is the one call the worker makes while it has nothing to do.
struct Counting {
    runs: AtomicUsize,
    idles: AtomicUsize,
    /// Size of the blob that each saved job writes, in bytes.
    blob: usize,
}

impl Counting {
    fn new(blob: usize) -> Arc<Self> {
        Arc::new(Self {
            runs: AtomicUsize::new(0),
            idles: AtomicUsize::new(0),
            blob,
        })
    }
}

impl JobHandler for Counting {
    fn kind(&self) -> JobKind {
        JobKind::Text
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>> {
        self.runs.fetch_add(jobs.len(), Ordering::SeqCst);
        let blob = self.blob;
        jobs.iter()
            .map(|_| {
                let save: SaveFn = Box::new(move |tx| {
                    tx.execute(
                        "INSERT INTO blobs (x) VALUES (zeroblob(?1))",
                        [i64::try_from(blob).unwrap()],
                    )?;
                    Ok(())
                });
                Ok(save)
            })
            .collect()
    }

    fn idle(&self, _idle_for: Duration) -> Option<Duration> {
        self.idles.fetch_add(1, Ordering::SeqCst);
        None
    }
}

fn blobs_env() -> Env {
    let env = setup();
    env.sql("CREATE TABLE blobs (x BLOB)");
    env
}

fn queued(env: &Env, n: usize) {
    for file in env.add_files(n) {
        env.enqueue(file, JobKind::Text, 0);
    }
}

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_held_index_claims_nothing_and_counts_the_work_as_blocked() {
    let env = blobs_env();
    queued(&env, 3);
    let h = Counting::new(1);
    let queue = env.queue(vec![h.clone() as Arc<dyn JobHandler>]);
    let state = queue.set_index_limit(Some(1)).unwrap();
    assert!(state.full, "{state:?}");

    assert!(matches!(
        queue.run_once().unwrap(),
        Step::Idle { next_due: None }
    ));
    assert_eq!(h.runs.load(Ordering::SeqCst), 0);
    assert_eq!(env.job_count(), 3, "held jobs stay queued");

    let status = queue.status().unwrap();
    assert_eq!(
        (
            status.waiting,
            status.retrying,
            status.running,
            status.failed
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(status.blocked, 3);
    assert!(status.index.full);
    // A held index is not work that goes on, so no time is given and nothing is left.
    let progress = queue.progress(JobKind::Text).unwrap();
    assert_eq!((progress.left, progress.seconds_left), (0, None));
}

#[test]
fn lifting_the_limit_lets_the_held_work_go_on() {
    let env = blobs_env();
    queued(&env, 2);
    let h = Counting::new(1);
    let queue = env.queue(vec![h.clone() as Arc<dyn JobHandler>]);
    queue.set_index_limit(Some(1)).unwrap();
    assert!(matches!(queue.run_once().unwrap(), Step::Idle { .. }));

    let state = queue.set_index_limit(None).unwrap();
    assert!(!state.full);
    assert_eq!(ran(queue.run_once()), 1);
    assert_eq!(ran(queue.run_once()), 1);
    assert_eq!(env.job_count(), 0);
}

#[test]
fn a_batch_may_pass_the_limit_by_its_own_size_but_nothing_after_it_runs() {
    let env = blobs_env();
    queued(&env, 3);
    let h = Counting::new(2 * 1024 * 1024);
    let queue = env.queue(vec![h.clone() as Arc<dyn JobHandler>]);
    let before = queue.set_index_limit(None).unwrap().bytes;
    queue.set_index_limit(Some(before + 1)).unwrap();

    assert_eq!(
        ran(queue.run_once()),
        1,
        "checked before the claim, so it runs"
    );
    assert_eq!(env.job_count(), 2);
    assert!(
        queue.refresh_index().unwrap().full,
        "the first job's two megabytes went over the limit"
    );
    assert!(matches!(queue.run_once().unwrap(), Step::Idle { .. }));
    assert_eq!(h.runs.load(Ordering::SeqCst), 1);
    assert_eq!(env.job_count(), 2);
}

#[test]
fn held_work_resumes_only_below_ninety_five_percent_of_the_limit() {
    let env = blobs_env();
    env.sql("INSERT INTO blobs (x) VALUES (zeroblob(3000000))");
    queued(&env, 1);
    let h = Counting::new(1);
    let queue = env.queue(vec![h.clone() as Arc<dyn JobHandler>]);
    let bytes = queue.refresh_index().unwrap().bytes;
    assert!(bytes > 0);

    // At the limit: held.
    assert!(queue.set_index_limit(Some(bytes)).unwrap().full);
    // Raised to about 1 % above the size: still held, because it is above 95 %.
    assert!(
        queue
            .set_index_limit(Some(bytes + bytes / 100))
            .unwrap()
            .full
    );
    assert_eq!(h.runs.load(Ordering::SeqCst), 0);
    // Raised to twice the size: room again, and the work goes on.
    assert!(!queue.set_index_limit(Some(bytes * 2)).unwrap().full);
    assert_eq!(ran(queue.run_once()), 1);
}

#[test]
fn a_limit_below_the_size_holds_and_a_restart_while_held_holds_again() {
    let env = blobs_env();
    queued(&env, 2);
    let h = Counting::new(1);
    {
        let queue = env.queue(vec![h.clone() as Arc<dyn JobHandler>]);
        assert!(queue.set_index_limit(Some(1)).unwrap().full);
    }
    // A new engine starts with the limit it reads from the settings, and is held at once.
    let queue = env.queue(vec![h.clone() as Arc<dyn JobHandler>]);
    assert!(queue.set_index_limit(Some(1)).unwrap().full);
    assert!(matches!(queue.run_once().unwrap(), Step::Idle { .. }));
    assert_eq!(h.runs.load(Ordering::SeqCst), 0);
    assert_eq!(env.job_count(), 2);
}

#[test]
fn a_held_worker_sleeps_and_wakes_when_the_limit_goes() {
    let env = blobs_env();
    queued(&env, 2);
    let h = Counting::new(1);
    let queue = Arc::new(env.queue(vec![h.clone() as Arc<dyn JobHandler>]));
    queue.set_index_limit(Some(1)).unwrap();
    let worker = queue.start().unwrap();

    // The worker asks the handler to free memory once when it first goes idle.
    wait_until("the worker to go idle", || {
        h.idles.load(Ordering::SeqCst) >= 1
    });
    // With the size checked every ten seconds, a spinning worker would ask many times here.
    std::thread::sleep(Duration::from_millis(800));
    let idles = h.idles.load(Ordering::SeqCst);
    assert!(
        idles <= 2,
        "the worker spins while held: {idles} idle calls"
    );
    assert_eq!(h.runs.load(Ordering::SeqCst), 0);

    // Lifting the limit wakes the worker at once; the work then runs without waiting ten seconds.
    queue.set_index_limit(None).unwrap();
    wait_until("the held jobs to run", || env.job_count() == 0);
    worker.stop();
}

#[test]
fn room_made_by_removing_rows_lets_held_work_go_on_by_itself() {
    let env = blobs_env();
    env.sql("INSERT INTO blobs (x) VALUES (zeroblob(3000000))");
    queued(&env, 2);
    let h = Counting::new(1);
    let queue = Arc::new(env.queue(vec![h.clone() as Arc<dyn JobHandler>]));
    let bytes = queue.refresh_index().unwrap().bytes;
    queue.set_index_limit(Some(bytes)).unwrap();
    let worker = queue.start().unwrap();
    wait_until("the worker to go idle", || {
        h.idles.load(Ordering::SeqCst) >= 1
    });

    // Removing the big rows frees pages (not the file), so the size falls under the resume share.
    env.sql("DELETE FROM blobs");
    queue.refresh_index().unwrap();
    wait_until("the held jobs to run", || env.job_count() == 0);
    worker.stop();
}
