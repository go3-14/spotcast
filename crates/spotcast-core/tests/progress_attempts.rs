//! Attempts count the tries since a job last saved something, so long work survives
//! crashes that are far apart, and work that kills the engine every time still stops.

mod queue_common;

use queue_common::{Env, FnHandler, setup};
use spotcast_core::JobKind;
use spotcast_core::queue::JobError;

/// What a kill leaves behind: the job is claimed, and nobody finishes it.
fn crash_during_the_next_run(env: &Env) {
    env.sql("UPDATE jobs SET state = 'running', attempts = attempts + 1, not_before = 0");
}

/// Starts a new engine, which recovers, and runs one step that saves some progress.
fn run_and_save_progress(env: &Env) {
    let handler = FnHandler::new(JobKind::ScannedPdf, 1, |_| vec![Err(JobError::Unfinished)]);
    let queue = env.queue(vec![handler]);
    env.clock.advance(3600);
    queue.run_once().unwrap();
}

#[test]
fn crashes_far_apart_do_not_fail_a_job_that_saves_progress() {
    let env = setup();
    let id = env.add_files(1)[0];
    env.enqueue(id, JobKind::ScannedPdf, 0);
    for _ in 0..12 {
        run_and_save_progress(&env);
        crash_during_the_next_run(&env);
    }
    run_and_save_progress(&env);
    let job = env.job(id, JobKind::ScannedPdf).unwrap();
    assert_eq!((job.state.as_str(), job.attempts), ("queued", 0));
}

#[test]
fn a_page_that_kills_the_engine_every_time_still_runs_out_of_attempts() {
    let env = setup();
    let id = env.add_files(1)[0];
    env.enqueue(id, JobKind::ScannedPdf, 0);
    run_and_save_progress(&env);
    for _ in 0..4 {
        crash_during_the_next_run(&env);
        env.queue(Vec::new());
    }
    assert_eq!(env.job(id, JobKind::ScannedPdf).unwrap().state, "failed");
}
