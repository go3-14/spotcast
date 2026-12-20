//! Searches while another thread changes the sections they read, and searches after a
//! cancelled one. Uses the real queue and text handler for the writes.

mod queue_common;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64};
use std::sync::{Arc, Barrier};
use std::thread;

use queue_common::{FakeClock, FakePower, START};
use spotcast_core::keywords::search;
use spotcast_core::queue::{JobHandler, Step};
use spotcast_core::text::TextHandler;
use spotcast_core::{Database, Error, JobKind, Queue};

const FILES: usize = 8;
const ROUNDS: usize = 300;
const SEARCHES: usize = 300;

struct World {
    dir: tempfile::TempDir,
    db: Arc<Database>,
    queue: Arc<Queue>,
    clock: Arc<FakeClock>,
    paths: Vec<PathBuf>,
}

/// A folder with `FILES` text files, each indexed once through the queue.
fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    let content = dir.path().join("content");
    fs::create_dir(&content).unwrap();
    let paths: Vec<PathBuf> = (0..FILES)
        .map(|i| content.join(format!("n{i}.txt")))
        .collect();
    for path in &paths {
        fs::write(path, "a target in the first line\n").unwrap();
    }
    let folder = content.display().to_string();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO folders (path, added_at) VALUES (?1, 0)",
            [folder],
        )?;
        let folder_id = tx.last_insert_rowid();
        for path in &paths {
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, ?2, ?3, 'text', 1, 1)",
                (
                    folder_id,
                    path.display().to_string(),
                    path.file_name().unwrap().to_string_lossy(),
                ),
            )?;
            let id = tx.last_insert_rowid();
            spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0)?;
        }
        Ok(())
    })
    .unwrap();
    let clock = Arc::new(FakeClock(AtomicI64::new(START)));
    let handlers: Vec<Arc<dyn JobHandler>> = vec![Arc::new(TextHandler::new(db.clone()))];
    let queue = Queue::new(
        db.clone(),
        handlers,
        Arc::new(FakePower(AtomicBool::new(false))),
        clock.clone(),
    )
    .unwrap();
    let world = World {
        dir,
        db,
        queue: Arc::new(queue),
        clock,
        paths,
    };
    world.drain();
    world
}

impl World {
    fn drain(&self) {
        loop {
            self.clock
                .0
                .fetch_add(1000, std::sync::atomic::Ordering::SeqCst);
            if let Step::Idle { next_due: None } = self.queue.run_once().unwrap() {
                return;
            }
        }
    }

    /// Changes the text of one file, so that it is indexed again.
    fn rewrite(&self, file: usize, round: usize) {
        let padding = "x".repeat(round % 40);
        let text = format!("{padding}\nline two\n{padding} target {round}\n");
        fs::write(&self.paths[file], text).unwrap();
        let path = self.paths[file].display().to_string();
        self.db
            .write(|tx| {
                let id: i64 =
                    tx.query_row("SELECT id FROM files WHERE path = ?1", [path], |r| r.get(0))?;
                spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0)
            })
            .unwrap();
        self.drain();
    }

    /// Removes the sections of one file, as if they were dropped.
    fn clear(&self, file: usize) {
        let path = self.paths[file].display().to_string();
        self.db
            .write(|tx| {
                tx.execute(
                    "DELETE FROM sections WHERE file_id = (SELECT id FROM files WHERE path = ?1)",
                    [path],
                )?;
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn searches_during_writes_never_fail_or_highlight_the_wrong_text() {
    let w = Arc::new(world());
    let start = Arc::new(Barrier::new(2));
    let writer = {
        let (w, start) = (w.clone(), start.clone());
        thread::spawn(move || {
            start.wait();
            for round in 0..ROUNDS {
                let file = round % FILES;
                if round % 3 == 2 {
                    w.clear(file);
                } else {
                    w.rewrite(file, round);
                }
            }
        })
    };
    let conn = w.db.reader().unwrap();
    start.wait();
    for n in 0..SEARCHES {
        let hits =
            search(&conn, "target", 10, None).unwrap_or_else(|e| panic!("search {n} failed: {e}"));
        for hit in &hits {
            assert!(
                !hit.matched.is_empty(),
                "search {n}: a hit has no highlight"
            );
            for range in &hit.matched {
                let word = hit.snippet.get(range.clone());
                assert_eq!(
                    word,
                    Some("target"),
                    "search {n}: bad highlight in {:?}",
                    hit.snippet
                );
            }
        }
    }
    writer.join().unwrap();
}

#[test]
fn a_cancelled_search_leaves_the_connection_usable() {
    let w = world();
    let conn = w.db.reader().unwrap();
    {
        // Keep a statement running, so the interrupt reaches the search.
        let mut stmt = conn.prepare("SELECT id FROM sections").unwrap();
        let mut rows = stmt.query([]).unwrap();
        rows.next().unwrap();
        conn.get_interrupt_handle().interrupt();
        let result = search(&conn, "target", 10, None);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    }
    assert!(
        conn.is_autocommit(),
        "the cancelled search left a transaction open"
    );

    // Data written after the cancel must be visible to the same connection.
    let path = w.dir.path().join("content").join("late.txt");
    fs::write(&path, "a late target arrives\n").unwrap();
    w.db
        .write(|tx| {
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (1, ?1, 'late.txt', 'text', 1, 1)",
                [path.display().to_string()],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO sections (file_id, ord, start_line, text) VALUES (?1, 0, 1, 'a late target arrives')",
                [id],
            )?;
            Ok(())
        })
        .unwrap();
    let hits = search(&conn, "late", 10, None).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].file.name, "late.txt");
}
