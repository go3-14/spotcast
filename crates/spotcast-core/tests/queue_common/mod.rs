#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use spotcast_core::queue::{ClaimedJob, JobError, JobHandler, PowerSource, SaveFn};
use spotcast_core::{Clock, Database, JobKind, Queue, Result, Step};

pub const START: i64 = 1_000_000;

pub struct FakeClock(pub AtomicI64);

impl FakeClock {
    pub fn set(&self, t: i64) {
        self.0.store(t, Ordering::SeqCst);
    }
    pub fn advance(&self, secs: i64) {
        self.0.fetch_add(secs, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

pub struct FakePower(pub AtomicBool);

impl PowerSource for FakePower {
    fn on_battery(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub struct Env {
    pub dir: tempfile::TempDir,
    pub db: Arc<Database>,
    pub clock: Arc<FakeClock>,
    pub power: Arc<FakePower>,
}

pub fn setup() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
        tx.execute(
            "CREATE TABLE results (file_id INTEGER NOT NULL, note TEXT NOT NULL DEFAULT '')",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    Env {
        dir,
        db,
        clock: Arc::new(FakeClock(AtomicI64::new(START))),
        power: Arc::new(FakePower(AtomicBool::new(false))),
    }
}

impl Env {
    /// Adds `n` files and returns their ids.
    pub fn add_files(&self, n: usize) -> Vec<i64> {
        add_files(&self.db, n)
    }

    pub fn enqueue(&self, file_id: i64, kind: JobKind, priority: i64) {
        self.db
            .write(|tx| spotcast_core::jobs::enqueue(tx, file_id, kind, priority))
            .unwrap();
    }

    pub fn queue(&self, handlers: Vec<Arc<dyn JobHandler>>) -> Queue {
        Queue::new(
            self.db.clone(),
            handlers,
            self.power.clone(),
            self.clock.clone(),
        )
        .unwrap()
    }

    pub fn sql(&self, sql: &str) {
        self.db
            .write(|tx| {
                tx.execute_batch(sql)?;
                Ok(())
            })
            .unwrap();
    }

    pub fn result_count(&self, file_id: i64) -> i64 {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM results WHERE file_id = ?1",
                [file_id],
                |r| r.get(0),
            )
            .unwrap()
    }

    pub fn total_results(&self) -> i64 {
        self.db
            .reader()
            .unwrap()
            .query_row("SELECT count(*) FROM results", [], |r| r.get(0))
            .unwrap()
    }

    pub fn job(&self, file_id: i64, kind: JobKind) -> Option<JobRow> {
        let conn = self.db.reader().unwrap();
        conn.query_row(
            "SELECT state, attempts, not_before, coalesce(last_error, ''), generation \
             FROM jobs WHERE file_id = ?1 AND kind = ?2",
            (file_id, kind.as_str()),
            |r| {
                Ok(JobRow {
                    state: r.get(0)?,
                    attempts: r.get(1)?,
                    not_before: r.get(2)?,
                    error: r.get(3)?,
                    generation: r.get(4)?,
                })
            },
        )
        .ok()
    }

    pub fn job_count(&self) -> i64 {
        self.db
            .reader()
            .unwrap()
            .query_row("SELECT count(*) FROM jobs", [], |r| r.get(0))
            .unwrap()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct JobRow {
    pub state: String,
    pub attempts: i64,
    pub not_before: i64,
    pub error: String,
    pub generation: i64,
}

pub fn add_files(db: &Database, n: usize) -> Vec<i64> {
    db.write(|tx| {
        let mut ids = Vec::new();
        for _ in 0..n {
            let i = tx.query_row("SELECT coalesce(max(id), 0) + 1 FROM files", [], |r| {
                r.get::<_, i64>(0)
            })?;
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (1, ?1, ?2, 'text', 1, 1)",
                (format!("/f/{i}.txt"), format!("{i}.txt")),
            )?;
            ids.push(tx.last_insert_rowid());
        }
        Ok(ids)
    })
    .unwrap()
}

/// A save step that writes one row into `results`.
pub fn save_result(file_id: i64) -> SaveFn {
    Box::new(move |tx| {
        tx.execute("INSERT INTO results (file_id) VALUES (?1)", [file_id])?;
        Ok(())
    })
}

type RunFn = dyn Fn(&[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>> + Send + Sync;

/// A handler made from a closure. It records the file ids of every batch it was given.
pub struct FnHandler {
    pub kind: JobKind,
    pub batch: usize,
    pub batches: Mutex<Vec<Vec<i64>>>,
    pub run: Box<RunFn>,
}

impl FnHandler {
    pub fn new(
        kind: JobKind,
        batch: usize,
        run: impl Fn(&[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            kind,
            batch,
            batches: Mutex::new(Vec::new()),
            run: Box::new(run),
        })
    }

    /// Saves one result row per job.
    pub fn saving(kind: JobKind, batch: usize) -> Arc<Self> {
        Self::new(kind, batch, |jobs| {
            jobs.iter().map(|j| Ok(save_result(j.file.id))).collect()
        })
    }

    pub fn failing(kind: JobKind, error: JobError) -> Arc<Self> {
        Self::new(kind, 1, move |jobs| {
            jobs.iter().map(|_| Err(error.clone())).collect()
        })
    }

    pub fn batches(&self) -> Vec<Vec<i64>> {
        self.batches.lock().unwrap().clone()
    }
}

impl JobHandler for FnHandler {
    fn kind(&self) -> JobKind {
        self.kind
    }
    fn max_batch(&self) -> usize {
        self.batch
    }
    fn run(&self, jobs: &[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>> {
        self.batches
            .lock()
            .unwrap()
            .push(jobs.iter().map(|j| j.file.id).collect());
        (self.run)(jobs)
    }
}

pub fn handlers(list: &[&Arc<FnHandler>]) -> Vec<Arc<dyn JobHandler>> {
    list.iter()
        .map(|h| (*h).clone() as Arc<dyn JobHandler>)
        .collect()
}

pub fn ran(step: Result<Step>) -> usize {
    match step.unwrap() {
        Step::Ran { jobs, .. } => jobs,
        other => panic!("expected a batch, got {other:?}"),
    }
}
