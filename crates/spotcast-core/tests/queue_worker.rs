mod queue_common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use queue_common::*;
use spotcast_core::queue::JobError;
use spotcast_core::{JobKind, Queue};

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn stop_time(worker: spotcast_core::Worker) -> Duration {
    let started = Instant::now();
    worker.stop();
    started.elapsed()
}

#[test]
fn a_wake_is_never_lost() {
    let env = setup();
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = Arc::new(env.queue(handlers(&[&h])));
    let worker = queue.start().unwrap();
    let files = env.add_files(300);
    for file in files {
        env.enqueue(file, JobKind::Text, 0);
        queue.wake();
        wait_for("the job to finish", || env.job_count() == 0);
    }
    assert_eq!(env.total_results(), 300);
    worker.stop();
}

#[test]
fn stop_returns_promptly_during_a_retry_wait() {
    let env = setup();
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let h = FnHandler::failing(JobKind::Text, JobError::Temporary("later".into()));
    let queue = Arc::new(env.queue(handlers(&[&h])));
    let worker = queue.start().unwrap();
    wait_for("the first try", || {
        env.job(f[0], JobKind::Text)
            .is_some_and(|j| j.attempts == 1 && j.state == "queued")
    });
    std::thread::sleep(Duration::from_millis(100));
    // The retry is 10 seconds away on this clock, and the clock never moves.
    assert!(stop_time(worker) < Duration::from_secs(1));
    assert_eq!(h.batches().len(), 1);
}

#[test]
fn stop_returns_promptly_during_a_battery_rest() {
    let env = setup();
    env.power.0.store(true, Ordering::SeqCst);
    let f = env.add_files(2);
    env.enqueue(f[0], JobKind::Text, 0);
    env.enqueue(f[1], JobKind::Text, 0);
    let h = FnHandler::new(JobKind::Text, 1, |jobs| {
        std::thread::sleep(Duration::from_millis(400));
        jobs.iter().map(|j| Ok(save_result(j.file.id))).collect()
    });
    let queue = Arc::new(env.queue(handlers(&[&h])));
    let worker = queue.start().unwrap();
    wait_for("the first job", || env.job_count() == 1);
    // The rest is three times 400 ms. A wake does not cut it short.
    queue.wake();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(h.batches().len(), 1, "the worker should be resting");
    assert!(stop_time(worker) < Duration::from_millis(500));
    assert_eq!(env.job_count(), 1);
}

#[test]
fn database_errors_wait_and_stop_and_wake_interrupt_the_wait() {
    let env = setup();
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = Arc::new(env.queue(handlers(&[&h])));
    env.sql("ALTER TABLE jobs RENAME TO jobs_away");
    let worker = queue.start().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // The thread survived the error and does not spin.
    env.sql("ALTER TABLE jobs_away RENAME TO jobs");
    queue.wake();
    wait_for("the job after the error", || env.total_results() == 1);
    assert_eq!(h.batches().len(), 1);

    env.sql("ALTER TABLE jobs RENAME TO jobs_away");
    queue.wake();
    std::thread::sleep(Duration::from_millis(100));
    assert!(stop_time(worker) < Duration::from_millis(500));
}

#[test]
fn a_paused_worker_sleeps_until_resumed() {
    let env = setup();
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = Arc::new(env.queue(handlers(&[&h])));
    queue.pause().unwrap();
    let worker = queue.start().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(env.job_count(), 1);
    queue.resume().unwrap();
    wait_for("the job after resume", || env.job_count() == 0);
    worker.stop();
}

#[test]
fn dropping_the_worker_stops_it() {
    let env = setup();
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = Arc::new(env.queue(handlers(&[&h])));
    let worker = queue.start().unwrap();
    let started = Instant::now();
    drop(worker);
    assert!(started.elapsed() < Duration::from_secs(1));
    // The queue can be started again.
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let worker = Queue::start(&queue).unwrap();
    queue.wake();
    wait_for("the job", || env.job_count() == 0);
    worker.stop();
}
