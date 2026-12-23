//! Hostile things inside a folder that the scanner meets: pipes and devices under file
//! names, and ignore files that are not what they seem. The scan runs on another thread,
//! so that a scan that blocks is reported as a failure rather than hanging the test.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::{Database, folders};

/// Longest a scan of a small folder may take.
const QUICK: Duration = Duration::from_secs(20);

/// Scans a folder with a new database. Returns how long the scan took, or None if it had
/// not finished when `QUICK` ran out. A scan that is still blocked stays blocked, on its
/// own thread, which the test does not wait for.
fn scan_within_limit(root: &Path) -> Option<Duration> {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    let folder = db.write(|tx| folders::add(tx, root)).unwrap();
    let scanner = Scanner::new(db.clone(), Arc::new(()));
    let (tx, rx) = std::sync::mpsc::channel();
    let began = Instant::now();
    std::thread::spawn(move || {
        let cancel = AtomicBool::new(false);
        let _ = scanner.scan_folder(&folder, &ScanOptions::default(), &cancel);
        let _ = tx.send(());
        drop(dir);
    });
    rx.recv_timeout(QUICK).ok().map(|()| began.elapsed())
}

fn mkfifo(path: &Path) {
    assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
}

#[test]
fn pipes_and_sockets_named_like_text_and_pictures_are_not_listed_and_do_not_block() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir_all(&root).unwrap();
    mkfifo(&root.join("a.txt"));
    mkfifo(&root.join("a.jpg"));
    fs::write(root.join("real.txt"), "words").unwrap();
    let took = scan_within_limit(&root).expect("the scan blocked on a named pipe");
    assert!(took < QUICK);
}

#[test]
fn a_device_link_named_like_a_picture_does_not_block_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink("/dev/zero", root.join("a.jpg")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", root.join("a.txt")).unwrap();
    assert!(
        scan_within_limit(&root).is_some(),
        "the scan blocked on a device link"
    );
}

/// A `.gitignore` that is a named pipe. The ignore rules of the walker open it with a plain
/// open, which waits for a writer for ever. Known to fail: the fix belongs in `scan/mod.rs`
/// (or in the walker's ignore setup), which this change does not touch. Run it with
/// `--ignored` to see the problem.
#[test]
#[ignore = "known bug: a named pipe called .gitignore blocks the scan; see the report"]
fn a_gitignore_that_is_a_named_pipe_does_not_block_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir_all(&root).unwrap();
    mkfifo(&root.join(".gitignore"));
    fs::write(root.join("real.txt"), "words").unwrap();
    assert!(
        scan_within_limit(&root).is_some(),
        "the scan blocked on a .gitignore pipe"
    );
}

#[test]
fn a_large_gitignore_is_read_and_the_scan_ends() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir_all(&root).unwrap();
    let mut rules = String::new();
    for i in 0..200_000 {
        rules.push_str(&format!("ignored-{i}/\n"));
    }
    fs::write(root.join(".gitignore"), &rules).unwrap();
    fs::write(root.join("real.txt"), "words").unwrap();
    let took = scan_within_limit(&root).expect("the scan did not end");
    println!("a {} MB .gitignore: scan took {took:?}", rules.len() >> 20);
    assert!(took < QUICK);
}
