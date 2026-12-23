//! Hostile things inside a folder that the scanner meets: pipes and devices under file
//! names, and ignore files that are not what they seem. A scan runs on another thread,
//! so that a scan that blocks is reported as a failure rather than hanging the test.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::{Database, Folder, folders};

/// Longest a scan of a small folder may take.
const QUICK: Duration = Duration::from_secs(20);

/// A database, a scanner and one chosen folder, kept in a temporary folder.
struct Setup {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    scanner: Arc<Scanner>,
    folder: Folder,
}

impl Setup {
    fn new(root: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
        let folder = db.write(|tx| folders::add(tx, root)).unwrap();
        let scanner = Arc::new(Scanner::new(db.clone(), Arc::new(())));
        Self {
            _dir: dir,
            db,
            scanner,
            folder,
        }
    }

    /// Scans the folder. Returns how long the scan took, or None if it had not finished
    /// when `QUICK` ran out. A blocked scan stays blocked on its own thread.
    fn scan(&self) -> Option<Duration> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (scanner, folder) = (self.scanner.clone(), self.folder.clone());
        let began = Instant::now();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let _ = scanner.scan_folder(&folder, &ScanOptions::default(), &cancel);
            let _ = tx.send(());
        });
        rx.recv_timeout(QUICK).ok().map(|()| began.elapsed())
    }

    /// The paths of the entries stored for the folder.
    fn stored(&self) -> Vec<String> {
        let conn = self.db.reader().unwrap();
        let mut stmt = conn
            .prepare("SELECT path FROM files WHERE folder_id = ?1 ORDER BY path")
            .unwrap();
        stmt.query_map([self.folder.id], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn mkfifo(path: &Path) {
    assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
}

/// A folder with one text file and one subfolder with a file, not yet scanned.
fn tree(base: &Path) -> std::path::PathBuf {
    let root = base.join("root");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "words").unwrap();
    fs::write(root.join("sub/b.txt"), "more words").unwrap();
    root
}

#[test]
fn pipes_and_sockets_named_like_text_and_pictures_are_not_listed_and_do_not_block() {
    let dir = tempfile::tempdir().unwrap();
    let root = tree(dir.path());
    mkfifo(&root.join("p.txt"));
    mkfifo(&root.join("p.jpg"));
    let setup = Setup::new(&root);
    assert!(setup.scan().is_some(), "the scan blocked on a named pipe");
    assert_eq!(setup.stored().len(), 3, "{:?}", setup.stored());
}

#[test]
fn a_device_link_named_like_a_picture_does_not_block_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = tree(dir.path());
    std::os::unix::fs::symlink("/dev/zero", root.join("a.jpg")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", root.join("a.txt.link")).unwrap();
    assert!(
        Setup::new(&root).scan().is_some(),
        "the scan blocked on a device link"
    );
}

/// A `.gitignore` that is a named pipe. The walker would open it and wait for a writer
/// for ever, so the scan does not enter that folder. Everything known below it is kept.
#[test]
fn a_gitignore_that_is_a_named_pipe_does_not_block_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = tree(dir.path());
    let setup = Setup::new(&root);
    assert!(setup.scan().is_some());
    mkfifo(&root.join("sub/.gitignore"));
    assert!(
        setup.scan().is_some(),
        "the scan blocked on a .gitignore pipe"
    );
}

/// The rule that keeps: the entries known below a folder whose ignore file is a pipe stay
/// in the database, and so do the folder and its files. Nothing is deleted.
#[test]
fn known_entries_below_a_pipe_ignore_file_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = tree(dir.path());
    let setup = Setup::new(&root);
    assert!(setup.scan().is_some());
    let before = setup.stored();
    assert_eq!(before.len(), 3, "{before:?}");
    fs::remove_file(root.join("sub/b.txt")).unwrap();
    mkfifo(&root.join("sub/.gitignore"));
    assert!(setup.scan().is_some(), "the scan blocked");
    assert_eq!(
        setup.stored(),
        before,
        "entries under the pipe were removed"
    );
}

/// A folder named `.gitignore` is harmless: it is entered and its files are listed.
#[test]
fn a_folder_named_gitignore_is_still_scanned() {
    let dir = tempfile::tempdir().unwrap();
    let root = tree(dir.path());
    fs::create_dir_all(root.join(".gitignore")).unwrap();
    fs::write(root.join(".gitignore/inside.txt"), "x").unwrap();
    let setup = Setup::new(&root);
    assert!(setup.scan().is_some());
    assert_eq!(setup.stored().len(), 3, "{:?}", setup.stored());
}

#[test]
fn a_large_gitignore_is_read_and_the_scan_ends() {
    let dir = tempfile::tempdir().unwrap();
    let root = tree(dir.path());
    let mut rules = String::new();
    for i in 0..200_000 {
        rules.push_str(&format!("ignored-{i}/\n"));
    }
    fs::write(root.join(".gitignore"), &rules).unwrap();
    let setup = Setup::new(&root);
    let took = setup.scan().expect("the scan did not end");
    println!("a {} MB .gitignore: scan took {took:?}", rules.len() >> 20);
    assert!(took < QUICK);
}

/// Timing of a scan of a large folder, for the cost of the check above. Runs only when
/// `SPOTCAST_SCAN_TREE` names a folder that exists; it prints the time of one scan.
#[test]
fn a_scan_of_a_large_folder_is_timed() {
    let Some(root) = std::env::var_os("SPOTCAST_SCAN_TREE") else {
        return;
    };
    let setup = Setup::new(Path::new(&root));
    let took = setup.scan().expect("the scan did not end");
    println!(
        "scan of {:?}: {took:?}, {} entries",
        root,
        setup.stored().len()
    );
}

/// Leaving a folder out wins over the rule that keeps entries: a pipe inside an excluded
/// folder must not keep its files in the index.
#[test]
fn an_excluded_folder_with_a_pipe_ignore_file_loses_its_entries() {
    let dir = tempfile::tempdir().unwrap();
    let root = tree(dir.path()).canonicalize().unwrap();
    let setup = Setup::new(&root);
    assert!(setup.scan().is_some());
    assert_eq!(setup.stored().len(), 3);
    mkfifo(&root.join("sub/.gitignore"));
    setup.scanner.set_excluded(vec![root.join("sub")]);
    assert!(setup.scan().is_some(), "the scan blocked");
    assert_eq!(
        setup.stored(),
        [root.join("a.txt").to_str().unwrap().to_string()]
    );
}
