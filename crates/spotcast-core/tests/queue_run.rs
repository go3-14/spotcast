mod queue_common;

use std::sync::Arc;

use queue_common::*;
use spotcast_core::queue::JobError;
use spotcast_core::{Error, JobKind, Queue, Step};

fn drain(env: &Env, queue: &Queue) {
    for _ in 0..1000 {
        env.clock.advance(1000);
        if let Step::Idle { next_due: None } = queue.run_once().unwrap() {
            return;
        }
    }
    panic!("the queue never became idle");
}

#[test]
fn highest_priority_first_then_oldest() {
    let env = setup();
    let files = env.add_files(4);
    for (file, priority) in files.iter().zip([0, 5, 5, 1]) {
        env.enqueue(*file, JobKind::Text, priority);
    }
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&h]));
    for _ in 0..4 {
        ran(queue.run_once());
    }
    assert_eq!(
        h.batches(),
        [[files[1]], [files[2]], [files[3]], [files[0]]]
    );
    assert_eq!(env.job_count(), 0);
    assert_eq!(env.total_results(), 4);
}

#[test]
fn batches_hold_untried_jobs_of_one_kind_and_priority() {
    let env = setup();
    let f = env.add_files(7);
    env.enqueue(f[0], JobKind::Text, 0);
    env.enqueue(f[1], JobKind::Image, 0);
    env.enqueue(f[2], JobKind::Text, 0);
    env.enqueue(f[3], JobKind::Text, 1);
    env.enqueue(f[4], JobKind::Text, 1);
    env.enqueue(f[5], JobKind::Text, 0);
    env.enqueue(f[6], JobKind::Text, 0);
    env.sql(&format!(
        "UPDATE jobs SET attempts = 1 WHERE file_id = {}",
        f[4]
    ));
    let text = FnHandler::saving(JobKind::Text, 3);
    let image = FnHandler::saving(JobKind::Image, 5);
    let queue = env.queue(handlers(&[&text, &image]));
    while let Step::Ran { .. } = queue.run_once().unwrap() {}
    // The tried job f4 runs alone, and does not join f3. The batch limit is 3.
    assert_eq!(
        text.batches(),
        [vec![f[3]], vec![f[4]], vec![f[0], f[2], f[5]], vec![f[6]]]
    );
    assert_eq!(image.batches(), [vec![f[1]]]);
    assert_eq!(env.job_count(), 0);
}

#[test]
fn kinds_without_a_handler_are_left_alone_and_do_not_block() {
    let env = setup();
    let f = env.add_files(2);
    env.enqueue(f[0], JobKind::Image, 9);
    env.enqueue(f[1], JobKind::Text, 0);
    let text = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&text]));
    ran(queue.run_once());
    assert_eq!(queue.run_once().unwrap(), Step::Idle { next_due: None });
    let row = env.job(f[0], JobKind::Image).unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("queued", 0));
    assert_eq!(text.batches(), [vec![f[1]]]);
}

#[test]
fn temporary_failures_are_retried_after_10_60_600_seconds_then_fail() {
    let env = setup();
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let h = FnHandler::failing(JobKind::Text, JobError::Temporary("busy".into()));
    let queue = env.queue(handlers(&[&h]));
    let mut now = START;
    for (attempt, delay) in [(1, 10), (2, 60), (3, 600)] {
        ran(queue.run_once());
        let row = env.job(f[0], JobKind::Text).unwrap();
        assert_eq!(row.state, "queued");
        assert_eq!(row.attempts, attempt);
        assert_eq!(row.not_before, now + delay);
        assert_eq!(row.error, "busy");
        // One second early: nothing is due yet.
        env.clock.set(now + delay - 1);
        assert_eq!(
            queue.run_once().unwrap(),
            Step::Idle {
                next_due: Some(now + delay)
            }
        );
        now += delay;
        env.clock.set(now);
    }
    ran(queue.run_once());
    let row = env.job(f[0], JobKind::Text).unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 4));
    assert_eq!(queue.run_once().unwrap(), Step::Idle { next_due: None });
    assert_eq!(h.batches().len(), 4);
}

#[test]
fn permanent_failure_is_final_and_listed_and_can_be_retried() {
    let env = setup();
    let f = env.add_files(2);
    env.enqueue(f[0], JobKind::Text, 0);
    env.enqueue(f[1], JobKind::Text, 0);
    let long = "é".repeat(1000);
    let message = long.clone();
    let h = FnHandler::new(JobKind::Text, 1, move |jobs| {
        jobs.iter()
            .map(|j| {
                if j.file.id == 1 {
                    Err(JobError::Permanent(message.clone()))
                } else {
                    Ok(save_result(j.file.id))
                }
            })
            .collect()
    });
    let queue = env.queue(handlers(&[&h]));
    ran(queue.run_once());
    ran(queue.run_once());
    let row = env.job(f[0], JobKind::Text).unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 1));
    assert_eq!(row.error.chars().count(), 300);
    assert!(long.starts_with(&row.error));

    let status = queue.status().unwrap();
    assert_eq!((status.failed, status.waiting, status.retrying), (1, 0, 0));
    let failures = queue.failures(10).unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].file_id, f[0]);
    assert_eq!(failures[0].path, "/f/1.txt");
    assert_eq!(failures[0].kind, JobKind::Text);
    assert_eq!(failures[0].attempts, 1);
    assert!(queue.failures(0).unwrap().is_empty());

    assert_eq!(queue.retry_failed().unwrap(), 1);
    let row = env.job(f[0], JobKind::Text).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.not_before),
        ("queued", 0, 0)
    );
    assert_eq!(row.error, "");
    assert_eq!(queue.retry_failed().unwrap(), 0);
}

#[test]
fn status_counts_each_state() {
    let env = setup();
    let f = env.add_files(4);
    for file in &f {
        env.enqueue(*file, JobKind::Text, 0);
    }
    env.sql("UPDATE jobs SET state = 'running', attempts = 1 WHERE file_id = 2");
    env.sql("UPDATE jobs SET attempts = 2 WHERE file_id = 3");
    env.sql("UPDATE jobs SET state = 'failed', attempts = 4 WHERE file_id = 4");
    let queue = env.queue(handlers(&[]));
    // Creating the queue recovered the running job.
    let status = queue.status().unwrap();
    assert_eq!(
        (
            status.waiting,
            status.retrying,
            status.running,
            status.failed
        ),
        (1, 2, 0, 1)
    );
    assert!(!status.paused && !status.on_battery);
    queue.pause().unwrap();
    assert!(queue.status().unwrap().paused);
}

#[test]
fn a_panicking_handler_makes_each_job_retry_alone() {
    let env = setup();
    let f = env.add_files(3);
    for file in &f {
        env.enqueue(*file, JobKind::Text, 0);
    }
    let first = std::sync::atomic::AtomicBool::new(true);
    let h = FnHandler::new(JobKind::Text, 3, move |jobs| {
        if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            panic!("boom");
        }
        jobs.iter().map(|j| Ok(save_result(j.file.id))).collect()
    });
    let queue = env.queue(handlers(&[&h]));
    assert_eq!(ran(queue.run_once()), 3);
    for file in &f {
        let row = env.job(*file, JobKind::Text).unwrap();
        assert_eq!(
            (row.state.as_str(), row.attempts, row.not_before),
            ("queued", 1, START + 10)
        );
    }
    env.clock.advance(10);
    while let Step::Ran { jobs, .. } = queue.run_once().unwrap() {
        assert_eq!(jobs, 1);
    }
    assert_eq!(env.total_results(), 3);
    assert_eq!(env.job_count(), 0);
}

#[test]
fn a_wrong_number_of_results_makes_each_job_retry_alone() {
    let env = setup();
    let f = env.add_files(3);
    for file in &f {
        env.enqueue(*file, JobKind::Text, 0);
    }
    let h = FnHandler::new(JobKind::Text, 3, |jobs| {
        if jobs.len() > 1 {
            vec![Ok(save_result(jobs[0].file.id))]
        } else {
            jobs.iter().map(|j| Ok(save_result(j.file.id))).collect()
        }
    });
    let queue = env.queue(handlers(&[&h]));
    assert_eq!(ran(queue.run_once()), 3);
    assert_eq!(env.total_results(), 0);
    env.clock.advance(10);
    while let Step::Ran { jobs, .. } = queue.run_once().unwrap() {
        assert_eq!(jobs, 1);
    }
    assert_eq!(env.total_results(), 3);
}

#[test]
fn a_save_that_fails_after_writing_leaves_nothing_behind() {
    let env = setup();
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let h = FnHandler::new(JobKind::Text, 1, |jobs| {
        jobs.iter()
            .map(|j| {
                let id = j.file.id;
                let save: spotcast_core::SaveFn = Box::new(move |tx| {
                    tx.execute("INSERT INTO results (file_id) VALUES (?1)", [id])?;
                    Err(Error::NotFound("disk is sad".into()))
                });
                Ok(save)
            })
            .collect()
    });
    let queue = env.queue(handlers(&[&h]));
    ran(queue.run_once());
    assert_eq!(env.total_results(), 0);
    let row = env.job(f[0], JobKind::Text).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.not_before),
        ("queued", 1, START + 10)
    );
    assert!(row.error.contains("could not save"));
}

#[test]
fn a_save_that_panics_is_a_temporary_failure() {
    let env = setup();
    let f = env.add_files(2);
    env.enqueue(f[0], JobKind::Text, 0);
    env.enqueue(f[1], JobKind::Text, 0);
    let h = FnHandler::new(JobKind::Text, 1, |jobs| {
        jobs.iter()
            .map(|j| {
                let id = j.file.id;
                let save: spotcast_core::SaveFn = Box::new(move |tx| {
                    tx.execute("INSERT INTO results (file_id) VALUES (?1)", [id])?;
                    if id == 1 {
                        panic!("boom");
                    }
                    Ok(())
                });
                Ok(save)
            })
            .collect()
    });
    let queue = env.queue(handlers(&[&h]));
    ran(queue.run_once());
    ran(queue.run_once());
    assert_eq!(env.result_count(f[0]), 0);
    assert_eq!(env.result_count(f[1]), 1);
    assert_eq!(env.job(f[0], JobKind::Text).unwrap().state, "queued");
}

#[test]
fn a_file_queued_again_during_the_run_drops_the_old_results() {
    let env = setup();
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let db = env.db.clone();
    let again = std::sync::atomic::AtomicBool::new(true);
    let h = FnHandler::new(JobKind::Text, 1, move |jobs| {
        if again.swap(false, std::sync::atomic::Ordering::SeqCst) {
            db.write(|tx| spotcast_core::jobs::enqueue(tx, jobs[0].file.id, JobKind::Text, 0))
                .unwrap();
        }
        jobs.iter().map(|j| Ok(save_result(j.file.id))).collect()
    });
    let queue = env.queue(handlers(&[&h]));
    ran(queue.run_once());
    assert_eq!(env.total_results(), 0, "the old results were dropped");
    let row = env.job(f[0], JobKind::Text).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.generation),
        ("queued", 0, 2)
    );
    ran(queue.run_once());
    assert_eq!(env.total_results(), 1);
    assert_eq!(env.job_count(), 0);
}

#[test]
fn an_old_failure_does_not_touch_a_job_queued_again() {
    let env = setup();
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let db = env.db.clone();
    let h = FnHandler::new(JobKind::Text, 1, move |jobs| {
        db.write(|tx| spotcast_core::jobs::enqueue(tx, jobs[0].file.id, JobKind::Text, 0))
            .unwrap();
        vec![Err(JobError::Permanent("old".into()))]
    });
    let queue = env.queue(handlers(&[&h]));
    ran(queue.run_once());
    let row = env.job(f[0], JobKind::Text).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.error.as_str()),
        ("queued", 0, "")
    );
}

#[test]
fn a_file_deleted_during_the_run_is_not_a_problem() {
    let env = setup();
    let f = env.add_files(2);
    env.enqueue(f[0], JobKind::Text, 0);
    env.enqueue(f[1], JobKind::Text, 0);
    let db = env.db.clone();
    let h = FnHandler::new(JobKind::Text, 2, move |jobs| {
        db.write(|tx| {
            tx.execute("DELETE FROM files WHERE id = ?1", [jobs[0].file.id])?;
            Ok(())
        })
        .unwrap();
        jobs.iter().map(|j| Ok(save_result(j.file.id))).collect()
    });
    let queue = env.queue(handlers(&[&h]));
    assert_eq!(ran(queue.run_once()), 2);
    assert_eq!(env.result_count(f[0]), 0);
    assert_eq!(env.result_count(f[1]), 1);
    assert_eq!(env.job_count(), 0);
}

#[test]
fn pause_survives_a_new_queue_and_resume_runs_again() {
    let env = setup();
    let f = env.add_files(1);
    env.enqueue(f[0], JobKind::Text, 0);
    let h = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&h]));
    assert!(!queue.is_paused());
    queue.pause().unwrap();
    assert_eq!(queue.run_once().unwrap(), Step::Paused);
    drop(queue);

    let queue = env.queue(handlers(&[&h]));
    assert!(queue.is_paused());
    assert_eq!(queue.run_once().unwrap(), Step::Paused);
    assert_eq!(env.job_count(), 1);
    queue.resume().unwrap();
    drop(queue);

    let queue = env.queue(handlers(&[&h]));
    assert!(!queue.is_paused());
    ran(queue.run_once());
    assert_eq!(env.total_results(), 1);
}

#[test]
fn one_bad_file_among_many_does_not_stop_the_others() {
    let env = setup();
    let f = env.add_files(60);
    for file in &f {
        env.enqueue(*file, JobKind::Text, 0);
    }
    let bad = f[17];
    let h = FnHandler::new(JobKind::Text, 8, move |jobs| {
        if jobs.iter().any(|j| j.file.id == bad) {
            panic!("this file crashes the handler");
        }
        jobs.iter().map(|j| Ok(save_result(j.file.id))).collect()
    });
    let queue = env.queue(handlers(&[&h]));
    drain(&env, &queue);
    assert_eq!(env.total_results(), 59);
    assert_eq!(env.result_count(bad), 0);
    let failures = queue.failures(10).unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].file_id, bad);
    assert_eq!(failures[0].attempts, 4);
}

#[test]
fn recovery_requeues_running_jobs_with_the_usual_delay() {
    let env = setup();
    let f = env.add_files(5);
    for file in &f {
        env.enqueue(*file, JobKind::Text, 0);
    }
    env.sql("UPDATE jobs SET state = 'running', attempts = file_id WHERE file_id <= 4");
    let queue = env.queue(handlers(&[]));
    let expect = [
        ("queued", 10),
        ("queued", 60),
        ("queued", 600),
        ("failed", 0),
    ];
    for (file, (state, delay)) in f.iter().zip(expect) {
        let row = env.job(*file, JobKind::Text).unwrap();
        assert_eq!(row.state, state);
        if state == "queued" {
            assert_eq!(row.not_before, START + delay);
        } else {
            assert_eq!(row.error, "the engine stopped while working on this file");
        }
    }
    let untouched = env.job(f[4], JobKind::Text).unwrap();
    assert_eq!(
        (untouched.state.as_str(), untouched.attempts),
        ("queued", 0)
    );
    let status = queue.status().unwrap();
    assert_eq!((status.running, status.failed), (0, 1));
}

#[test]
fn two_handlers_for_one_kind_are_refused() {
    let env = setup();
    let a = FnHandler::saving(JobKind::Text, 1);
    let b = FnHandler::saving(JobKind::Text, 1);
    let result = Queue::new(
        env.db.clone(),
        handlers(&[&a, &b]),
        env.power.clone(),
        Arc::clone(&env.clock) as Arc<_>,
    );
    assert!(result.is_err());
}

#[test]
fn an_unfinished_run_is_queued_again_without_an_attempt_or_a_done_count() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let env = setup();
    let f = env.add_files(2);
    env.enqueue(f[0], JobKind::Embed, -2);
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = runs.clone();
    // Stops early twice, then finishes.
    let embed = FnHandler::new(JobKind::Embed, 1, move |jobs| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        jobs.iter()
            .map(|j| {
                if n < 2 {
                    Err(JobError::Unfinished)
                } else {
                    Ok(save_result(j.file.id))
                }
            })
            .collect()
    });
    let text = FnHandler::saving(JobKind::Text, 1);
    let queue = env.queue(handlers(&[&embed, &text]));

    // The first run stops early. Text work queued meanwhile runs before the job again.
    ran(queue.run_once());
    env.enqueue(f[1], JobKind::Text, 0);
    let row = env.job(f[0], JobKind::Embed).unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("queued", 0));
    assert_eq!((row.not_before, row.error.as_str()), (0, ""));
    assert_eq!(queue.progress(JobKind::Embed).unwrap().done, 0);
    ran(queue.run_once());
    assert_eq!(text.batches(), [vec![f[1]]]);
    assert_eq!(
        embed.batches().len(),
        1,
        "the text job ran before the second try"
    );

    // The second stop, then the finish. Only the finished run counts as done.
    ran(queue.run_once());
    assert_eq!(env.job(f[0], JobKind::Embed).unwrap().attempts, 0);
    assert_eq!(queue.progress(JobKind::Embed).unwrap().done, 0);
    ran(queue.run_once());
    assert_eq!(env.job_count(), 0);
    assert_eq!(env.result_count(f[0]), 1);
    assert_eq!(queue.progress(JobKind::Embed).unwrap().done, 1);
    assert_eq!(queue.status().unwrap().failed, 0);
}
