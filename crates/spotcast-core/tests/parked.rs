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

/// The size limit and an away folder hold work for reasons of their own: lifting one must
/// not release what the other holds, and neither costs an attempt.
#[test]
fn the_size_limit_and_an_away_folder_hold_work_independently() {
    let env = setup();
    let id = env.add_files(1)[0];
    env.sql("INSERT INTO folders (path, added_at) VALUES ('/g', 0)");
    env.sql(
        "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
         VALUES (2, '/g/x.txt', 'x.txt', 'text', 1, 1)",
    );
    let other = id + 1;
    env.enqueue(id, JobKind::Text, 0);
    env.enqueue(other, JobKind::Text, 0);
    set_folder(&env, FolderState::Unavailable);
    let queue = env.queue(vec![saving(JobKind::Text)]);
    let attempts = |file| env.job(file, JobKind::Text).map(|j| j.attempts);

    // Any database is bigger than one byte, so everything is held.
    assert!(queue.set_index_limit(Some(1)).unwrap().full);
    drain(&queue);
    assert_eq!((attempts(id), attempts(other)), (Some(0), Some(0)));
    assert_eq!(queue.status().unwrap().blocked, 2);

    // Lifting the limit releases only the folder that is there.
    queue.set_index_limit(None).unwrap();
    drain(&queue);
    assert_eq!((attempts(id), attempts(other)), (Some(0), None));

    // The folder coming back does not release what the limit holds.
    queue.set_index_limit(Some(1)).unwrap();
    set_folder(&env, FolderState::Ready);
    drain(&queue);
    assert_eq!(attempts(id), Some(0));
    assert_eq!(queue.status().unwrap().blocked, 1);

    queue.set_index_limit(None).unwrap();
    drain(&queue);
    assert_eq!(env.total_results(), 2);
}

/// A pipe in the place of a file is refused by the reader. The file is there, so the job
/// must not wait for the scanner, and nothing is wrong with the index.
#[cfg(unix)]
#[test]
fn a_pipe_in_the_place_of_a_file_is_not_a_missing_file() {
    let env = setup();
    let path = env.dir.path().join("a.txt");
    let made = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    let id = env.add_files(1)[0];
    env.sql(&format!("UPDATE files SET path = '{}'", path.display()));
    env.enqueue(id, JobKind::Text, 0);
    let queue = env.queue(vec![Arc::new(spotcast_core::text::TextHandler::new(
        env.db.clone(),
    ))]);
    queue.keep_jobs_of_missing_files();
    assert!(matches!(queue.run_once().unwrap(), Step::Ran { .. }));
    assert_eq!(env.job(id, JobKind::Text), None);
    assert!(!spotcast_core::check::damage_seen());
}
