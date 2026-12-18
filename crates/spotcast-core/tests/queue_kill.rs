//! Kills a real process while it works, again and again, and checks that no result is
//! lost or saved twice. The helper is this same test program, started with an
//! environment variable.

mod queue_common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use queue_common::{FakePower, FnHandler, save_result};
use spotcast_core::queue::JobHandler;
use spotcast_core::{Clock, Database, JobKind, Queue, Step};

const DB_VAR: &str = "SPOTCAST_QUEUE_HELPER_DB";

/// One millisecond counts as one second, so the retry delays of 10, 60 and 600 seconds
/// take 10, 60 and 600 ms here, and keep growing across processes.
struct MillisClock;

impl Clock for MillisClock {
    fn now(&self) -> i64 {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        i64::try_from(ms).unwrap()
    }
}

/// Not a real test. When started by the tests below it works the queue until it is empty.
#[test]
fn helper_process() {
    let Ok(path) = std::env::var(DB_VAR) else {
        return;
    };
    let db = Arc::new(Database::open(Path::new(&path)).unwrap());
    let handler = FnHandler::new(JobKind::Text, 3, |jobs| {
        std::thread::sleep(Duration::from_millis(2));
        jobs.iter()
            .map(|job| {
                if job.file.path.contains("poison") {
                    std::process::abort();
                }
                Ok(save_result(job.file.id))
            })
            .collect()
    });
    let queue = Queue::new(
        db,
        vec![handler as Arc<dyn JobHandler>],
        Arc::new(FakePower(false.into())),
        Arc::new(MillisClock),
    )
    .unwrap();
    loop {
        match queue.run_once().unwrap() {
            Step::Ran { .. } => {}
            Step::Idle {
                next_due: Some(due),
            } => {
                let wait = u64::try_from(due - MillisClock.now()).unwrap_or(0).max(1);
                std::thread::sleep(Duration::from_millis(wait));
            }
            Step::Idle { next_due: None } | Step::Paused => std::process::exit(0),
        }
    }
}

fn spawn_helper(db: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["helper_process", "--exact", "--test-threads=1"])
        .env(DB_VAR, db)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_exit(mut child: Child) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.success();
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the helper did not finish");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn prepare(files: &[String]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spotcast.db");
    let db = Database::open(&path).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
        tx.execute("CREATE TABLE results (file_id INTEGER NOT NULL)", [])?;
        for name in files {
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (1, ?1, ?1, 'text', 1, 1)",
                [format!("/f/{name}")],
            )?;
            let id = tx.last_insert_rowid();
            spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0)?;
        }
        Ok(())
    })
    .unwrap();
    (dir, path)
}

fn count(db: &Database, sql: &str) -> i64 {
    db.reader()
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

#[test]
fn killing_the_process_again_and_again_loses_and_repeats_nothing() {
    let names: Vec<String> = (0..300).map(|i| format!("{i}.txt")).collect();
    let (_dir, path) = prepare(&names);

    // Kill the helper once it has saved this many results, so every kill lands at
    // another point of the work.
    for target in [15, 50, 90, 140, 190, 240] {
        let mut child = spawn_helper(&path);
        let db = Database::open(&path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while count(&db, "SELECT count(*) FROM results") < target {
            if child.try_wait().unwrap().is_some() || Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(wait_exit(spawn_helper(&path)));

    let db = Database::open(&path).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM jobs"), 0);
    assert_eq!(count(&db, "SELECT count(*) FROM results"), 300);
    assert_eq!(
        count(&db, "SELECT count(DISTINCT file_id) FROM results"),
        300,
        "every file has a result, and only one"
    );
}

#[test]
fn a_file_that_aborts_the_process_every_time_ends_up_failed() {
    let mut names: Vec<String> = (0..30).map(|i| format!("{i}.txt")).collect();
    names.insert(14, "poison.txt".into());
    let (_dir, path) = prepare(&names);

    let mut aborted = 0;
    loop {
        if wait_exit(spawn_helper(&path)) {
            break;
        }
        aborted += 1;
        assert!(aborted <= 6, "the poisoned file keeps being retried");
    }
    // One abort for each of its four attempts. The fifth start marks it failed.
    assert_eq!(aborted, 4);

    let db = Database::open(&path).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM results"), 30);
    assert_eq!(
        count(&db, "SELECT count(DISTINCT file_id) FROM results"),
        30
    );
    assert_eq!(
        count(&db, "SELECT count(*) FROM jobs WHERE state = 'failed'"),
        1
    );
    assert_eq!(count(&db, "SELECT count(*) FROM jobs"), 1);
    let error: String = db
        .reader()
        .unwrap()
        .query_row("SELECT last_error FROM jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(error, "the engine stopped while working on this file");
}
