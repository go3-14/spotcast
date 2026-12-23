//! Text jobs run through the real queue, with a fake clock.

mod queue_common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use queue_common::{FakeClock, FakePower, START};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use spotcast_core::queue::{JobHandler, Step};
use spotcast_core::text::{MAX_TEXT_BYTES, SECTION_BYTES, TextHandler};
use spotcast_core::{Database, JobKind, Queue};

struct World {
    dir: tempfile::TempDir,
    db: Arc<Database>,
    clock: Arc<FakeClock>,
    queue: Queue,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    let folder = dir.path().join("content");
    fs::create_dir(&folder).unwrap();
    let path = folder.display().to_string();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO folders (path, added_at) VALUES (?1, 0)",
            [path],
        )?;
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
    World {
        dir,
        db,
        clock,
        queue,
    }
}

impl World {
    fn content_dir(&self) -> PathBuf {
        self.dir.path().join("content")
    }

    /// Writes a file, adds its entry and queues it for text.
    fn add(&self, name: &str, bytes: &[u8]) -> (i64, PathBuf) {
        let path = self.content_dir().join(name);
        fs::write(&path, bytes).unwrap();
        let id = self.add_entry(&path);
        (id, path)
    }

    fn add_entry(&self, path: &Path) -> i64 {
        let display = path.display().to_string();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        self.db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (1, ?1, ?2, 'text', 1, 1)",
                    (display, name),
                )?;
                let id = tx.last_insert_rowid();
                spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0)?;
                Ok(id)
            })
            .unwrap()
    }

    fn requeue(&self, id: i64) {
        self.db
            .write(|tx| spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0))
            .unwrap();
    }

    /// Runs the queue until nothing is due.
    fn run(&self) {
        for _ in 0..1000 {
            self.clock.advance(1000);
            if let Step::Idle { next_due: None } = self.queue.run_once().unwrap() {
                self.check_index();
                return;
            }
        }
        panic!("the queue never became idle");
    }

    fn reader(&self) -> Connection {
        self.db.reader().unwrap()
    }

    fn sections(&self, id: i64) -> Vec<(i64, Option<i64>, String)> {
        let conn = self.reader();
        let mut stmt = conn
            .prepare("SELECT ord, start_line, text FROM sections WHERE file_id = ?1 ORDER BY ord")
            .unwrap();
        stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn section_ids(&self, id: i64) -> Vec<i64> {
        let conn = self.reader();
        let mut stmt = conn
            .prepare("SELECT id FROM sections WHERE file_id = ?1 ORDER BY ord")
            .unwrap();
        stmt.query_map([id], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn text_of(&self, id: i64) -> String {
        self.sections(id).into_iter().map(|s| s.2).collect()
    }

    fn hash(&self, id: i64) -> Option<Vec<u8>> {
        self.reader()
            .query_row("SELECT content_hash FROM files WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn job_error(&self, id: i64) -> Option<(String, String)> {
        self.reader()
            .query_row(
                "SELECT state, coalesce(last_error, '') FROM jobs WHERE file_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()
    }

    /// True if the file has a job of any kind that is not an embed job. Text stored
    /// with sections queues an embed job, which is checked on its own.
    fn job_exists(&self, id: i64) -> bool {
        self.reader()
            .query_row(
                "SELECT count(*) FROM jobs WHERE file_id = ?1 AND kind <> 'embed'",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            > 0
    }

    /// The FTS index must agree with the sections table.
    fn check_index(&self) {
        self.db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO sections_fts(sections_fts, rank) VALUES ('integrity-check', 1)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
    }
}

fn joined_check(world: &World, id: i64, expected: &str) {
    assert_eq!(world.text_of(id), expected);
}

#[test]
fn utf8_text_is_stored_with_bom_removed() {
    let w = world();
    let (id, _) = w.add("a.txt", b"\xEF\xBB\xBFhello\nworld\n");
    w.run();
    joined_check(&w, id, "hello\nworld\n");
    assert_eq!(
        w.hash(id),
        Some(Sha256::digest(b"\xEF\xBB\xBFhello\nworld\n").to_vec())
    );
    assert!(!w.job_exists(id));
}

#[test]
fn utf16_with_bom_in_both_byte_orders() {
    let w = world();
    let le: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(
            "caf\u{e9}\nsecond"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        )
        .collect();
    let be: Vec<u8> = [0xFE, 0xFF]
        .into_iter()
        .chain(
            "caf\u{e9}\nsecond"
                .encode_utf16()
                .flat_map(u16::to_be_bytes),
        )
        .collect();
    let (le_id, _) = w.add("le.txt", &le);
    let (be_id, _) = w.add("be.txt", &be);
    w.run();
    joined_check(&w, le_id, "caf\u{e9}\nsecond");
    joined_check(&w, be_id, "caf\u{e9}\nsecond");
}

#[test]
fn utf16_without_bom_is_not_text() {
    let w = world();
    let (id, _) = w.add("nobom.txt", b"h\0i\0 \0t\0");
    w.run();
    assert_eq!(w.sections(id), []);
    assert!(w.hash(id).is_some());
}

#[test]
fn crlf_and_lone_cr_become_newlines() {
    let w = world();
    let (id, _) = w.add("lines.txt", b"one\r\ntwo\rthree\r\n");
    w.run();
    joined_check(&w, id, "one\ntwo\nthree\n");
}

#[test]
fn control_characters_become_spaces_but_tabs_stay() {
    let w = world();
    let (id, _) = w.add("ctl.txt", b"a\x07b\tc\x1bd");
    w.run();
    joined_check(&w, id, "a b\tc d");
}

#[test]
fn binary_has_no_sections_but_a_hash() {
    let w = world();
    let (id, _) = w.add("blob.bin", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR");
    w.run();
    assert_eq!(w.sections(id), []);
    assert!(w.hash(id).is_some());
}

#[test]
fn empty_file_has_a_hash_and_no_sections() {
    let w = world();
    let (id, _) = w.add("empty.txt", b"");
    w.run();
    assert_eq!(w.sections(id), []);
    assert_eq!(w.hash(id), Some(Sha256::digest(b"").to_vec()));
}

#[test]
fn too_big_file_is_not_read_and_clears_old_sections() {
    let w = world();
    let (id, path) = w.add("grow.txt", b"old words here\n");
    w.run();
    assert_eq!(w.text_of(id), "old words here\n");

    let big = vec![b'a'; MAX_TEXT_BYTES as usize + 1];
    fs::write(&path, &big).unwrap();
    w.requeue(id);
    w.run();
    assert_eq!(w.sections(id), []);
    assert_eq!(w.hash(id), None);
    assert!(!w.job_exists(id));
}

#[test]
fn file_at_the_size_limit_is_read() {
    let w = world();
    let mut bytes = vec![b'a'; MAX_TEXT_BYTES as usize - 4];
    bytes.extend(b" end");
    let (id, _) = w.add("limit.txt", &bytes);
    w.run();
    assert_eq!(w.text_of(id).len(), MAX_TEXT_BYTES as usize - 4 + 4);
}

#[test]
fn one_huge_line_is_split_and_joins_back() {
    let w = world();
    let text = "lorem ipsum ".repeat(10_000);
    let (id, _) = w.add("huge.txt", text.as_bytes());
    w.run();
    let rows = w.sections(id);
    assert!(rows.len() > 1);
    assert!(rows.iter().all(|r| r.2.len() <= SECTION_BYTES));
    assert!(rows.iter().all(|r| r.1 == Some(1)));
    assert_eq!(
        rows.iter().map(|r| r.0).collect::<Vec<_>>(),
        (0..rows.len() as i64).collect::<Vec<_>>()
    );
    joined_check(&w, id, &text);
}

#[test]
fn sections_join_back_and_start_lines_are_right() {
    let w = world();
    let text: String = (0..300)
        .map(|i| format!("line {i} {}\n", "x".repeat(300)))
        .collect();
    let (id, _) = w.add("many.txt", text.as_bytes());
    w.run();
    let rows = w.sections(id);
    assert!(rows.len() > 1);
    joined_check(&w, id, &text);
    let mut offset = 0;
    for (_, start_line, section) in &rows {
        let expected = 1 + text[..offset].matches('\n').count() as i64;
        assert_eq!(*start_line, Some(expected));
        offset += section.len();
    }
}

#[test]
fn start_line_after_a_split_long_line_is_correct() {
    let w = world();
    let text = format!("first\n{}\nlast line", "b".repeat(70_000));
    let (id, _) = w.add("split.txt", text.as_bytes());
    w.run();
    let rows = w.sections(id);
    joined_check(&w, id, &text);
    assert_eq!(rows.first().map(|r| r.1), Some(Some(1)));
    // The tail of the long line and the last line all start on line 2.
    assert!(rows[1..].iter().all(|r| r.1 == Some(2)));
}

#[test]
fn unchanged_contents_keep_the_same_sections() {
    let w = world();
    let (id, _) = w.add("same.txt", b"stable text\nmore\n");
    w.run();
    let before = w.section_ids(id);
    assert_eq!(before.len(), 1);
    w.requeue(id);
    w.run();
    assert_eq!(w.section_ids(id), before);
}

#[test]
fn changed_contents_replace_the_sections() {
    let w = world();
    let (id, path) = w.add("change.txt", b"alpha beta\n");
    w.run();
    let before = w.section_ids(id);
    fs::write(&path, "gamma delta\nepsilon\n").unwrap();
    w.requeue(id);
    w.run();
    let after = w.section_ids(id);
    assert_eq!(after.len(), 1);
    assert!(after.iter().all(|id| !before.contains(id)));
    joined_check(&w, id, "gamma delta\nepsilon\n");
    let stale: i64 = w
        .reader()
        .query_row(
            "SELECT count(*) FROM sections WHERE text LIKE '%alpha%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stale, 0);
}

#[test]
fn a_file_that_has_gone_saves_nothing_and_succeeds() {
    let w = world();
    let path = w.content_dir().join("ghost.txt");
    let id = w.add_entry(&path);
    w.run();
    assert_eq!(w.sections(id), []);
    assert_eq!(w.hash(id), None);
    assert!(!w.job_exists(id));
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_fails_permanently_without_its_name() {
    use std::os::unix::fs::PermissionsExt;
    let w = world();
    let (id, path) = w.add("secret-name.txt", b"text");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&path).is_ok() {
        // Running as root: permissions do not apply, so there is nothing to test.
        return;
    }
    w.run();
    let (state, error) = w.job_error(id).expect("the job is kept");
    assert_eq!(state, "failed");
    assert!(error.contains("permission denied"));
    assert!(!error.contains("secret-name"));
    assert_eq!(w.sections(id), []);
}

#[cfg(unix)]
#[test]
fn a_named_pipe_does_not_block_the_worker() {
    let w = world();
    let pipe = w.content_dir().join("pipe.txt");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    if !made.map(|s| s.success()).unwrap_or(false) {
        return;
    }
    let id = w.add_entry(&pipe);
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        w.run();
        let rows = w.sections(id);
        let _ = tx.send((rows, w.hash(id)));
        drop(w);
    });
    let (rows, hash) = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the worker blocked on a named pipe");
    handle.join().unwrap();
    assert_eq!(rows, []);
    assert_eq!(hash, None);
}

#[test]
fn text_jobs_run_in_batches_of_sixteen() {
    let w = world();
    for i in 0..20 {
        w.add(&format!("f{i}.txt"), format!("file {i}\n").as_bytes());
    }
    match w.queue.run_once().unwrap() {
        Step::Ran { jobs, .. } => assert_eq!(jobs, 16),
        other => panic!("expected a batch, got {other:?}"),
    }
    w.run();
    assert_eq!(
        w.reader()
            .query_row("SELECT count(*) FROM sections", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        20
    );
}

/// A text file is replaced by a named pipe after it was scanned and before its job runs.
/// The job must end without waiting for a writer, the old text must go, and the next
/// file must still be read. The run happens on another thread, so a blocked job fails the
/// test rather than hanging it.
#[cfg(unix)]
#[test]
fn a_pipe_that_replaced_a_text_file_ends_its_job_and_the_next_is_read() {
    let w = world();
    let (old, path) = w.add("a.txt", b"old words here\n");
    w.run();
    assert_eq!(w.text_of(old), "old words here\n");

    fs::remove_file(&path).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    w.requeue(old);
    let (next, _) = w.add("b.txt", b"new words\n");
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            w.run();
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("the text job waited for the pipe");
    });
    assert_eq!(w.sections(old), []);
    assert_eq!(w.hash(old), None);
    assert!(!w.job_exists(old));
    assert_eq!(w.text_of(next), "new words\n");
    assert!(!w.job_exists(next));
}
