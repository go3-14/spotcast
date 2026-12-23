//! A file that is edited and then renamed while its job still waits. The job must not be
//! lost when it looks at the old path first, or the index keeps the old text for good.

mod queue_common;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64};

use queue_common::{FakeClock, FakePower, START};
use spotcast_core::queue::{JobHandler, Step};
use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::text::TextHandler;
use spotcast_core::{ChangeSink, Database, FileChange, Folder, Queue, folders};

struct NoSink;

impl ChangeSink for NoSink {
    fn apply(&self, _: &[FileChange]) {}
}

fn scan(scanner: &Scanner, folder: &Folder) {
    scanner
        .scan_folder(folder, &ScanOptions::default(), &AtomicBool::new(false))
        .unwrap();
}

fn drain(queue: &Queue) {
    while matches!(queue.run_once().unwrap(), Step::Ran { .. }) {}
}

#[test]
fn an_edited_file_renamed_before_its_job_runs_is_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let docs = dir.path().join("docs");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join("before.txt"), "the old words").unwrap();
    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    let folder = db.write(|tx| folders::add(tx, &docs)).unwrap();
    let scanner = Scanner::new(db.clone(), Arc::new(NoSink));
    let clock = Arc::new(FakeClock(AtomicI64::new(START)));
    let handlers: Vec<Arc<dyn JobHandler>> = vec![Arc::new(TextHandler::new(db.clone()))];
    let queue = Queue::new(
        db.clone(),
        handlers,
        Arc::new(FakePower(AtomicBool::new(false))),
        clock,
    )
    .unwrap();
    queue.keep_jobs_of_missing_files();
    scan(&scanner, &folder);
    drain(&queue);

    fs::write(docs.join("before.txt"), "quite different new words").unwrap();
    scan(&scanner, &folder);
    fs::rename(docs.join("before.txt"), docs.join("after.txt")).unwrap();
    // The worker gets there before the scanner has seen the rename.
    drain(&queue);
    scan(&scanner, &folder);
    drain(&queue);

    let text: String = db
        .reader()
        .unwrap()
        .query_row("SELECT text FROM sections", [], |r| r.get(0))
        .unwrap();
    assert_eq!(text, "quite different new words");
}
