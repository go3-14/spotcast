//! Jobs of a chosen folder that cannot be reached wait without being run, and a file
//! that is missing from a folder that can be reached is looked for less and less often.

mod queue_common;

use std::sync::Arc;

use queue_common::{Env, FnHandler, START, save_result, setup};
use spotcast_core::folders::{self, FolderState};
use spotcast_core::{JobKind, Queue, Step};

fn saving(kind: JobKind) -> Arc<FnHandler> {
    FnHandler::new(kind, 4, |batch| {
        batch.iter().map(|j| Ok(save_result(j.file.id))).collect()
    })
}

fn set_folder(env: &Env, state: FolderState) {
    env.db.write(|tx| folders::set_state(tx, 1, state)).unwrap();
}

/// Changes when anything was written by another connection.
fn version(conn: &rusqlite::Connection) -> i64 {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap()
}

fn drain(queue: &Queue) {
    while matches!(queue.run_once().unwrap(), Step::Ran { .. }) {}
}

#[test]
fn an_unreachable_folder_causes_no_claims_and_no_writes() {
    for state in [FolderState::Unavailable, FolderState::Emptied] {
        let env = setup();
        let files = env.add_files(200);
        let (before, after) = files.split_at(150);
        for &id in before {
            env.enqueue(id, JobKind::Text, 0);
        }
        set_folder(&env, state);
        // Work queued while the folder is away waits too.
        for &id in after {
            env.enqueue(id, JobKind::Image, -1);
        }
        let text = saving(JobKind::Text);
        let image = saving(JobKind::Image);
        let queue = env.queue(vec![text.clone(), image.clone()]);
        let reader = env.db.reader().unwrap();
        let written = version(&reader);
        for _ in 0..5 {
            assert_eq!(queue.run_once().unwrap(), Step::Idle { next_due: None });
            env.clock.advance(3600);
        }
        assert_eq!(version(&reader), written);
        assert!(text.batches.lock().unwrap().is_empty());
        assert!(image.batches.lock().unwrap().is_empty());
        let status = queue.status().unwrap();
        assert_eq!(status.blocked, 200);
        assert_eq!((status.waiting, status.waiting_images), (0, 0));
        assert_eq!(queue.progress(JobKind::Text).unwrap().left, 0);

        set_folder(&env, FolderState::Ready);
        assert_eq!(queue.status().unwrap().blocked, 0);
        drain(&queue);
        assert_eq!(env.total_results(), 200);
    }
}

#[test]
fn a_missing_file_is_looked_for_less_and_less_often() {
    let env = setup();
    let id = env.add_files(1)[0];
    env.enqueue(id, JobKind::Text, 0);
    set_folder(&env, FolderState::Ready);
    let queue = env.queue(vec![saving(JobKind::Text)]);
    queue.keep_jobs_of_missing_files();
    let mut now = START;
    for wait in [60, 600, 3600, 3600, 3600] {
        assert!(matches!(queue.run_once().unwrap(), Step::Ran { .. }));
        let job = env.job(id, JobKind::Text).unwrap();
        assert_eq!((job.attempts, job.not_before - now), (0, wait));
        now = job.not_before;
        env.clock.set(now);
    }
    // A folder that comes back is looked at without the wait.
    assert!(matches!(queue.run_once().unwrap(), Step::Ran { .. }));
    set_folder(&env, FolderState::Unavailable);
    set_folder(&env, FolderState::Ready);
    assert_eq!(env.job(id, JobKind::Text).unwrap().not_before, 0);
}
