//! The settings' gates on the queue: kinds switched off, battery pause and progress.
mod queue_common;

use std::sync::atomic::Ordering;

use queue_common::*;
use spotcast_core::user_settings::Battery;
use spotcast_core::{JobKind, Step};

#[test]
fn a_kind_switched_off_is_not_claimed_and_is_not_work_left() {
    let env = setup();
    let files = env.add_files(3);
    for file in &files {
        env.enqueue(*file, JobKind::Text, 0);
    }
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&h]));
    queue.set_gates(vec![JobKind::Text], Battery::Slow);
    assert!(matches!(
        queue.run_once().unwrap(),
        Step::Idle { next_due: None }
    ));
    assert!(h.batches().is_empty());
    let status = queue.status().unwrap();
    assert_eq!((status.waiting, status.retrying, status.blocked), (0, 0, 3));
    let progress = queue.progress(JobKind::Text).unwrap();
    assert_eq!((progress.left, progress.seconds_left), (0, None));
    assert_eq!(env.job_count(), 3);

    // Switched on again: the work goes on, and the worker is woken for it.
    queue.set_gates(Vec::new(), Battery::Slow);
    assert_eq!(queue.progress(JobKind::Text).unwrap().left, 3);
    for _ in 0..3 {
        assert_eq!(ran(queue.run_once()), 1);
    }
    assert_eq!(env.job_count(), 0);
}

#[test]
fn battery_pause_claims_nothing_on_battery() {
    let env = setup();
    let files = env.add_files(2);
    for file in &files {
        env.enqueue(*file, JobKind::Text, 0);
    }
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&h]));
    queue.set_gates(Vec::new(), Battery::Pause);
    env.power.0.store(true, Ordering::SeqCst);
    assert!(matches!(queue.run_once().unwrap(), Step::Paused));
    assert!(h.batches().is_empty());
    assert_eq!(queue.progress(JobKind::Text).unwrap().seconds_left, None);
    assert_eq!(queue.progress(JobKind::Text).unwrap().left, 2);
}

#[test]
fn battery_pause_does_not_hold_work_on_the_mains() {
    let env = setup();
    let files = env.add_files(1);
    env.enqueue(files[0], JobKind::Text, 0);
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&h]));
    queue.set_gates(Vec::new(), Battery::Pause);
    assert_eq!(ran(queue.run_once()), 1);
}

#[test]
fn normal_battery_setting_still_claims_on_battery() {
    let env = setup();
    env.add_files(1);
    env.enqueue(1, JobKind::Text, 0);
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&h]));
    queue.set_gates(Vec::new(), Battery::Normal);
    env.power.0.store(true, Ordering::SeqCst);
    assert_eq!(ran(queue.run_once()), 1);
    assert_eq!(queue.battery(), Battery::Normal);
}

#[test]
fn progress_counts_finished_jobs_per_kind_and_gives_no_estimate_until_twenty() {
    let env = setup();
    let files = env.add_files(30);
    for file in &files {
        env.enqueue(*file, JobKind::Text, 0);
    }
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&h]));
    for _ in 0..19 {
        ran(queue.run_once());
    }
    let progress = queue.progress(JobKind::Text).unwrap();
    assert_eq!((progress.done, progress.left), (19, 11));
    assert_eq!(progress.seconds_left, None);
    ran(queue.run_once());
    let progress = queue.progress(JobKind::Text).unwrap();
    assert_eq!((progress.done, progress.left), (20, 10));
    // The fake jobs take almost no time, so the estimate is small but known.
    assert!(
        progress.seconds_left.is_some_and(|s| s <= 1),
        "{progress:?}"
    );
    // Nothing is measured for photos, so they have no estimate and no done jobs.
    let photos = queue.progress(JobKind::Image).unwrap();
    assert_eq!(
        (photos.done, photos.left, photos.seconds_left),
        (0, 0, None)
    );
}
