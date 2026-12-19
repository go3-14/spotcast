//! Handlers that are not ready, and the idle hooks that free their memory.

mod queue_common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use queue_common::*;
use spotcast_core::queue::{ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_core::{JobKind, Step};

/// Wraps a handler and lets a test decide whether it is ready.
struct Gate {
    open: AtomicBool,
    inner: Arc<FnHandler>,
}

impl JobHandler for Gate {
    fn kind(&self) -> JobKind {
        self.inner.kind()
    }
    fn max_batch(&self) -> usize {
        self.inner.max_batch()
    }
    fn ready(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }
    fn run(&self, jobs: &[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>> {
        self.inner.run(jobs)
    }
}

/// Records every call to `idle` and answers with a fixed value.
struct Idler {
    answer: Option<Duration>,
    calls: Mutex<Vec<Duration>>,
}

impl Idler {
    fn new(answer: Option<Duration>) -> Arc<Self> {
        Arc::new(Self {
            answer,
            calls: Mutex::new(Vec::new()),
        })
    }
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
    fn last(&self) -> Option<Duration> {
        self.calls.lock().unwrap().last().copied()
    }
}

impl JobHandler for Idler {
    fn kind(&self) -> JobKind {
        JobKind::Image
    }
    fn run(&self, jobs: &[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>> {
        jobs.iter()
            .map(|_| Err(JobError::Temporary("unused".into())))
            .collect()
    }
    fn idle(&self, idle_for: Duration) -> Option<Duration> {
        self.calls.lock().unwrap().push(idle_for);
        self.answer
    }
}

/// Waits until `check` holds, or fails after a long limit.
fn wait_until(what: &str, check: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < limit, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_not_ready_kind_is_blocked_and_not_claimed() {
    let env = setup();
    let files = env.add_files(3);
    env.enqueue(files[0], JobKind::Text, 0);
    env.enqueue(files[1], JobKind::Image, -1);
    env.enqueue(files[2], JobKind::Image, -1);
    let text = FnHandler::saving(JobKind::Text, 1);
    let image = Arc::new(Gate {
        open: AtomicBool::new(false),
        inner: FnHandler::saving(JobKind::Image, 4),
    });
    let handlers: Vec<Arc<dyn JobHandler>> = vec![text.clone(), image.clone()];
    let queue = env.queue(handlers);

    assert_eq!(ran(queue.run_once()), 1);
    assert!(matches!(
        queue.run_once().unwrap(),
        Step::Idle { next_due: None }
    ));
    let status = queue.status().unwrap();
    assert_eq!(status.blocked, 2);
    assert_eq!(status.waiting, 0);
    assert_eq!(status.waiting_images, 2);
    assert!(image.inner.batches().is_empty());

    // Once ready, the same jobs are claimed in one batch.
    image.open.store(true, Ordering::SeqCst);
    assert_eq!(ran(queue.run_once()), 2);
    let status = queue.status().unwrap();
    assert_eq!(status.blocked, 0);
    assert_eq!(status.waiting_images, 0);
}

#[test]
fn idle_hook_gets_the_time_since_the_last_run_and_its_answer_wakes_the_worker() {
    let env = setup();
    let files = env.add_files(1);
    env.enqueue(files[0], JobKind::Text, 0);
    let text = FnHandler::saving(JobKind::Text, 1);
    let idler = Idler::new(Some(Duration::from_millis(20)));
    let queue = Arc::new(env.queue(vec![text, idler.clone() as Arc<dyn JobHandler>]));
    let worker = queue.start().unwrap();
    queue.wake();
    wait_until("the first idle call", || idler.count() >= 2);
    // The idler never ran, so its idle time is zero. It is called again after its answer.
    assert_eq!(idler.calls.lock().unwrap()[0], Duration::ZERO);
    worker.stop();
}

#[test]
fn an_idle_handler_with_nothing_to_free_is_not_woken_again() {
    let env = setup();
    let idler = Idler::new(None);
    let queue = Arc::new(env.queue(vec![idler.clone() as Arc<dyn JobHandler>]));
    let worker = queue.start().unwrap();
    queue.wake();
    wait_until("the first idle call", || idler.count() >= 1);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        idler.count(),
        1,
        "nothing due and nothing to free: no wake-ups"
    );
    worker.stop();
}

#[test]
fn pausing_asks_idle_handlers_to_free_at_once() {
    let env = setup();
    let idler = Idler::new(None);
    let queue = Arc::new(env.queue(vec![idler.clone() as Arc<dyn JobHandler>]));
    let worker = queue.start().unwrap();
    queue.pause().unwrap();
    wait_until("the paused idle call", || {
        idler.last() == Some(Duration::MAX)
    });
    worker.stop();
}
