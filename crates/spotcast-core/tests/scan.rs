//! Scanner tests. Every test works in a generated temporary folder.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use rusqlite::OptionalExtension;
use spotcast_core::files::{ChangeSink, FileChange};
use spotcast_core::scan::{MAX_TEXT_BYTES, ScanOptions, ScanOutcome, ScanReport, Scanner};
use spotcast_core::{Database, Error, Folder, FolderState, folders};
use tempfile::TempDir;

/// Sub-second part of a time, so that the name rule does not apply to a move.
const FRACTION: u32 = 123_456_789;

#[derive(Default)]
struct RecordingSink {
    calls: AtomicUsize,
    state: Mutex<SinkState>,
}

#[derive(Default)]
struct SinkState {
    paths: HashMap<i64, String>,
    removed: HashSet<i64>,
    removed_twice: bool,
}

impl ChangeSink for RecordingSink {
    fn apply(&self, changes: &[FileChange]) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut state = self.state.lock().unwrap();
        for change in changes {
            match change {
                FileChange::Upserted(entry) => {
                    state.paths.insert(entry.id, entry.path.clone());
                }
                FileChange::Removed(id) => {
                    state.paths.remove(id);
                    if !state.removed.insert(*id) {
                        state.removed_twice = true;
                    }
                }
            }
        }
    }
}

/// A database, a recording sink and a scanner, in a fresh temporary folder.
struct Harness {
    _dir: TempDir,
    base: PathBuf,
    db: Arc<Database>,
    sink: Arc<RecordingSink>,
    scanner: Scanner,
}

impl Harness {
    fn new() -> Self {
        // No leading dot: a dot folder above a fixture would change the browser-name rule.
        let dir = tempfile::Builder::new().prefix("scan-").tempdir().unwrap();
        let base = plain_path(fs::canonicalize(dir.path()).unwrap());
        let db = Arc::new(Database::open(&base.join("spotcast.db")).unwrap());
        let sink = Arc::new(RecordingSink::default());
        let scanner = Scanner::new(db.clone(), sink.clone());
        Self {
            _dir: dir,
            base,
            db,
            sink,
            scanner,
        }
    }

    /// A folder named "root" under the temporary base, added as a chosen folder.
    fn root(&self) -> (PathBuf, Folder) {
        let root = self.base.join("root");
        fs::create_dir_all(&root).unwrap();
        let folder = self.add(&root);
        // The path as stored, which is the canonical form.
        (PathBuf::from(&folder.path), folder)
    }

    fn add(&self, path: &Path) -> Folder {
        self.db.write(|tx| folders::add(tx, path)).unwrap()
    }

    fn folder(&self, id: i64) -> Folder {
        folders::list(&self.db.reader().unwrap())
            .unwrap()
            .into_iter()
            .find(|f| f.id == id)
            .unwrap()
    }

    fn scan(&self, folder: &Folder) -> ScanReport {
        self.scan_with(folder, &ScanOptions::default())
    }

    /// Scans, then checks that the sink's view equals the files table, and that no id
    /// was reported removed twice.
    fn scan_with(&self, folder: &Folder, options: &ScanOptions) -> ScanReport {
        let current = self.folder(folder.id);
        let cancel = AtomicBool::new(false);
        let report = self
            .scanner
            .scan_folder(&current, options, &cancel)
            .unwrap();
        self.assert_mirror();
        report
    }

    fn assert_mirror(&self) {
        let state = self.sink.state.lock().unwrap();
        assert!(!state.removed_twice, "an id was reported removed twice");
        let table: HashMap<i64, String> = self.query_map("SELECT id, path FROM files");
        assert_eq!(state.paths, table, "sink view differs from the files table");
    }

    fn query_map(&self, sql: &str) -> HashMap<i64, String> {
        let conn = self.db.reader().unwrap();
        let mut stmt = conn.prepare(sql).unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db
            .reader()
            .unwrap()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    fn id_of(&self, path: &Path) -> Option<i64> {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT id FROM files WHERE path = ?1",
                [native(path)],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    fn parent_of(&self, path: &Path) -> Option<i64> {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT parent_id FROM files WHERE path = ?1",
                [native(path)],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .query_map("SELECT id, path FROM files")
            .into_values()
            .collect();
        paths.sort();
        paths
    }

    fn add_section(&self, file_id: i64, text: &str) {
        self.db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO sections (file_id, ord, text) VALUES (?1, 0, ?2)",
                    (file_id, text),
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn sections_of(&self, file_id: i64) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM sections WHERE file_id = {file_id}"
        ))
    }

    fn text_job_names(&self) -> Vec<String> {
        let conn = self.db.reader().unwrap();
        let mut stmt = conn
            .prepare("SELECT f.name FROM jobs j JOIN files f ON f.id = j.file_id WHERE j.kind = 'text' ORDER BY f.name")
            .unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn sink_calls(&self) -> usize {
        self.sink.calls.load(Ordering::SeqCst)
    }
}

/// Removes the `\\?\` prefix that canonical paths get on Windows, so that they match
/// the stored paths. The prefix is not needed for the file system calls.
fn plain_path(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy().into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => path,
    }
}

/// The path as the database stores it. Rebuilt from its components, so the separator
/// is the system's own, whatever the test joined it with.
fn native(path: &Path) -> String {
    path.components()
        .collect::<PathBuf>()
        .to_str()
        .unwrap()
        .to_string()
}

fn write(path: &Path, contents: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn stamp(path: &Path, nanos_into_second: u32) {
    let time = UNIX_EPOCH + Duration::new(1_700_000_000, nanos_into_second);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// True when this process can read a folder it has locked. Root can, so tests that
/// need a real permission error check this first.
#[cfg(unix)]
fn permissions_apply(locked: &Path) -> bool {
    fs::read_dir(locked).is_err()
}

#[test]
fn first_scan_adds_everything_with_correct_parents() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("a.txt"), b"alpha");
    write(&root.join("sub/b.txt"), b"beta");
    write(&root.join("sub/deep/c.md"), b"# gamma");

    let report = h.scan(&folder);
    assert_eq!(report.outcome, ScanOutcome::Completed);
    assert_eq!(report.added, 5);
    assert_eq!(h.parent_of(&root.join("a.txt")), None);
    let sub = h.id_of(&root.join("sub")).unwrap();
    let deep = h.id_of(&root.join("sub/deep")).unwrap();
    assert_eq!(h.parent_of(&root.join("sub")), None);
    assert_eq!(h.parent_of(&root.join("sub/b.txt")), Some(sub));
    assert_eq!(h.parent_of(&root.join("sub/deep")), Some(sub));
    assert_eq!(h.parent_of(&root.join("sub/deep/c.md")), Some(deep));
    assert_eq!(h.folder(folder.id).state, FolderState::Ready);
}

#[test]
fn second_scan_of_unchanged_folder_writes_nothing() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("a.txt"), b"alpha");
    write(&root.join("sub/b.txt"), b"beta");
    h.scan(&folder);

    let conn = h.db.reader().unwrap();
    let version_before: i64 = conn
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .unwrap();
    let calls_before = h.sink_calls();

    let report = h.scan(&folder);
    assert_eq!(report.outcome, ScanOutcome::Completed);
    assert_eq!(
        (report.added, report.changed, report.moved, report.removed),
        (0, 0, 0, 0)
    );
    assert_eq!(report.unchanged, 3);
    let version_after: i64 = conn
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        version_before, version_after,
        "a write committed during an unchanged scan"
    );
    assert_eq!(h.sink_calls(), calls_before);
}

#[cfg(unix)]
#[test]
fn symlink_loops_terminate_and_symlinks_are_not_listed() {
    use std::os::unix::fs::symlink;
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("real.txt"), b"real");
    fs::create_dir_all(root.join("dir")).unwrap();
    symlink(&root, root.join("dir/loop")).unwrap();
    symlink(root.join("real.txt"), root.join("link.txt")).unwrap();

    let report = h.scan(&folder);
    assert_eq!(report.outcome, ScanOutcome::Completed);
    assert!(h.id_of(&root.join("real.txt")).is_some());
    assert!(h.id_of(&root.join("link.txt")).is_none());
    assert!(h.id_of(&root.join("dir/loop")).is_none());
    assert_eq!(report.added, 2, "real.txt and dir only");
}

#[cfg(unix)]
#[test]
fn denied_folders_are_never_opened() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("node_modules/pkg/index.js"), b"x");
    write(&root.join(".ssh/id_note.txt"), b"x");
    write(&root.join("visible.txt"), b"ok");
    set_mode(&root.join("node_modules"), 0o000);
    set_mode(&root.join(".ssh"), 0o000);
    let options = ScanOptions {
        skip_hidden: false,
        ..ScanOptions::default()
    };

    let report = h.scan_with(&folder, &options);
    if permissions_apply(&root.join("node_modules")) {
        assert_eq!(report.unreadable, 0, "a denied folder was opened");
    }
    assert!(h.id_of(&root.join("visible.txt")).is_some());
    assert!(
        h.paths()
            .iter()
            .all(|p| !p.contains("node_modules") && !p.contains(".ssh"))
    );

    set_mode(&root.join("node_modules"), 0o755);
    set_mode(&root.join(".ssh"), 0o755);
}

#[test]
fn gitignore_is_respected_inside_a_repository_only() {
    let h = Harness::new();
    let (root, folder) = h.root();
    fs::create_dir_all(root.join(".git")).unwrap();
    write(&root.join(".gitignore"), b"ignored.txt\n");
    write(&root.join("ignored.txt"), b"x");
    write(&root.join("kept.txt"), b"x");
    h.scan(&folder);
    assert!(h.id_of(&root.join("ignored.txt")).is_none());
    assert!(h.id_of(&root.join("kept.txt")).is_some());

    // A .gitignore above the chosen folder is not consulted.
    let outer = h.base.join("outer");
    write(&outer.join(".gitignore"), b"inner.txt\n");
    write(&outer.join("inner/inner.txt"), b"x");
    let inner = h.add(&outer.join("inner"));
    h.scan(&inner);
    assert!(h.id_of(&outer.join("inner/inner.txt")).is_some());
}

#[test]
fn changed_size_and_changed_mtime_are_updated_in_place() {
    let h = Harness::new();
    let (root, folder) = h.root();
    let file = root.join("a.txt");
    write(&file, b"short");
    h.scan(&folder);
    let id = h.id_of(&file).unwrap();

    write(&file, b"much longer contents");
    let report = h.scan(&folder);
    assert_eq!(report.changed, 1);
    assert_eq!(h.id_of(&file), Some(id));

    stamp(&file, FRACTION);
    let report = h.scan(&folder);
    assert_eq!(report.changed, 1);
    assert_eq!(h.id_of(&file), Some(id));
}

#[test]
fn deleted_file_and_deleted_folder_tree_are_reported_once_each() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("gone.txt"), b"x");
    write(&root.join("keep.txt"), b"x");
    write(&root.join("tree/a/b/c.txt"), b"x");
    write(&root.join("tree/a/d.txt"), b"x");
    h.scan(&folder);
    let before = h.paths().len();

    fs::remove_file(root.join("gone.txt")).unwrap();
    fs::remove_dir_all(root.join("tree")).unwrap();
    let report = h.scan(&folder);
    assert_eq!(report.removed, 6, "gone.txt, tree, a, b, c.txt and d.txt");
    assert_eq!(h.paths().len(), before - 6);
}

#[test]
fn file_replaced_by_folder_of_same_name() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("x"), b"was a file");
    h.scan(&folder);
    let old = h.id_of(&root.join("x")).unwrap();

    fs::remove_file(root.join("x")).unwrap();
    write(&root.join("x/y.txt"), b"inside");
    let report = h.scan(&folder);
    assert_eq!(report.outcome, ScanOutcome::Completed);
    let new_folder = h.id_of(&root.join("x")).unwrap();
    assert_ne!(new_folder, old);
    assert!(h.id_of(&root.join("x/y.txt")).is_some());
}

#[test]
fn folder_replaced_by_file_of_same_name() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("d/inner.txt"), b"x");
    h.scan(&folder);
    let old_folder = h.id_of(&root.join("d")).unwrap();

    fs::remove_dir_all(root.join("d")).unwrap();
    write(&root.join("d"), b"now a file");
    h.scan(&folder);
    let new_file = h.id_of(&root.join("d")).unwrap();
    assert_ne!(new_file, old_folder);
    assert!(h.id_of(&root.join("d/inner.txt")).is_none());
}

#[test]
fn renamed_file_keeps_its_id_and_sections() {
    let h = Harness::new();
    let (root, folder) = h.root();
    let before = root.join("a.txt");
    write(&before, b"hello world");
    stamp(&before, FRACTION);
    h.scan(&folder);
    let id = h.id_of(&before).unwrap();
    h.add_section(id, "hello world");
    let generation =
        |h: &Harness| h.count(&format!("SELECT generation FROM jobs WHERE file_id = {id}"));
    let generation_before = generation(&h);

    fs::rename(&before, root.join("b.txt")).unwrap();
    let report = h.scan(&folder);
    assert_eq!(report.moved, 1);
    assert_eq!((report.added, report.removed), (0, 0));
    assert_eq!(h.id_of(&root.join("b.txt")), Some(id));
    assert!(h.id_of(&before).is_none());
    assert_eq!(h.sections_of(id), 1);
    assert_eq!(
        generation(&h),
        generation_before,
        "a moved file is not queued again"
    );
}

#[test]
fn renamed_folder_keeps_file_ids_and_sections() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("d/x.txt"), b"same bytes");
    write(&root.join("d/y.md"), b"# notes");
    h.scan(&folder);
    let x = h.id_of(&root.join("d/x.txt")).unwrap();
    h.add_section(x, "same bytes");

    fs::rename(root.join("d"), root.join("e")).unwrap();
    let report = h.scan(&folder);
    assert_eq!(report.moved, 2);
    assert_eq!(h.id_of(&root.join("e/x.txt")), Some(x));
    assert_eq!(h.sections_of(x), 1);
    assert!(h.id_of(&root.join("d")).is_none());
    assert!(h.id_of(&root.join("d/x.txt")).is_none());
}

#[test]
fn file_moved_out_of_a_removed_folder_is_reparented_first() {
    let h = Harness::new();
    let (root, folder) = h.root();
    let file = root.join("old/f.txt");
    write(&file, b"keep me");
    stamp(&file, FRACTION);
    h.scan(&folder);
    let id = h.id_of(&file).unwrap();

    fs::create_dir_all(root.join("new")).unwrap();
    fs::rename(&file, root.join("new/f.txt")).unwrap();
    fs::remove_dir(root.join("old")).unwrap();
    let report = h.scan(&folder);
    assert_eq!(report.moved, 1);
    assert_eq!(h.id_of(&root.join("new/f.txt")), Some(id));
    assert_eq!(
        h.parent_of(&root.join("new/f.txt")),
        h.id_of(&root.join("new"))
    );
    assert!(h.id_of(&root.join("old")).is_none());
}

#[test]
fn file_moved_out_of_a_folder_replaced_by_a_file() {
    let h = Harness::new();
    let (root, folder) = h.root();
    let file = root.join("d/f.txt");
    write(&file, b"keep me");
    stamp(&file, FRACTION);
    h.scan(&folder);
    let id = h.id_of(&file).unwrap();

    fs::rename(&file, root.join("f.txt")).unwrap();
    fs::remove_dir(root.join("d")).unwrap();
    write(&root.join("d"), b"now a file");
    let report = h.scan(&folder);
    assert_eq!(report.moved, 1);
    assert_eq!(h.id_of(&root.join("f.txt")), Some(id));
    assert!(h.id_of(&root.join("d")).is_some());
}

#[test]
fn identical_candidates_are_not_treated_as_a_move() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("a.txt"), b"12345");
    write(&root.join("b.txt"), b"12345");
    stamp(&root.join("a.txt"), FRACTION);
    stamp(&root.join("b.txt"), FRACTION);
    h.scan(&folder);
    let old_a = h.id_of(&root.join("a.txt")).unwrap();
    let old_b = h.id_of(&root.join("b.txt")).unwrap();

    fs::remove_file(root.join("a.txt")).unwrap();
    fs::remove_file(root.join("b.txt")).unwrap();
    write(&root.join("c.txt"), b"12345");
    stamp(&root.join("c.txt"), FRACTION);
    let report = h.scan(&folder);
    assert_eq!(report.moved, 0);
    assert_eq!(report.added, 1);
    let new_c = h.id_of(&root.join("c.txt")).unwrap();
    assert!(new_c != old_a && new_c != old_b);
}

#[cfg(unix)]
#[test]
fn unreadable_subfolder_keeps_its_known_entries() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("locked/f.txt"), b"x");
    h.scan(&folder);
    let id = h.id_of(&root.join("locked/f.txt")).unwrap();

    set_mode(&root.join("locked"), 0o000);
    let report = h.scan(&folder);
    assert_eq!(report.outcome, ScanOutcome::Completed);
    if permissions_apply(&root.join("locked")) {
        assert!(report.unreadable >= 1);
    }
    assert_eq!(h.id_of(&root.join("locked/f.txt")), Some(id));
    set_mode(&root.join("locked"), 0o755);
}

#[test]
fn missing_root_keeps_entries_and_recovers() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("a.txt"), b"x");
    h.scan(&folder);
    let before = h.paths();

    let away = h.base.join("root-away");
    fs::rename(&root, &away).unwrap();
    let report = h.scan(&folder);
    assert_eq!(report.outcome, ScanOutcome::Unavailable);
    assert_eq!(h.paths(), before);
    assert_eq!(h.folder(folder.id).state, FolderState::Unavailable);

    fs::rename(&away, &root).unwrap();
    let report = h.scan(&folder);
    assert_eq!(report.outcome, ScanOutcome::Completed);
    assert_eq!(h.paths(), before);
    assert_eq!(h.folder(folder.id).state, FolderState::Ready);
}

#[test]
fn emptied_root_keeps_entries_until_accepted() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("a.txt"), b"x");
    write(&root.join("sub/b.txt"), b"x");
    h.scan(&folder);
    let before = h.paths();

    fs::remove_dir_all(&root).unwrap();
    fs::create_dir(&root).unwrap();
    let report = h.scan(&folder);
    assert_eq!(report.outcome, ScanOutcome::Emptied);
    assert_eq!(h.paths(), before);
    assert_eq!(h.folder(folder.id).state, FolderState::Emptied);

    let accept = ScanOptions {
        accept_empty: true,
        ..ScanOptions::default()
    };
    let report = h.scan_with(&folder, &accept);
    assert_eq!(report.outcome, ScanOutcome::Completed);
    assert_eq!(report.removed, 3);
    assert!(h.paths().is_empty());
    assert_eq!(h.folder(folder.id).state, FolderState::Ready);
}

#[test]
fn cancel_stops_and_removes_nothing() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("a.txt"), b"x");
    write(&root.join("b.txt"), b"x");
    h.scan(&folder);
    let before = h.paths();

    fs::remove_file(root.join("a.txt")).unwrap();
    write(&root.join("c.txt"), b"x");
    let cancel = AtomicBool::new(true);
    let report = h
        .scanner
        .scan_folder(&h.folder(folder.id), &ScanOptions::default(), &cancel)
        .unwrap();
    assert_eq!(report.outcome, ScanOutcome::Cancelled);
    assert_eq!(h.paths(), before);
}

#[test]
fn sink_view_matches_the_table_through_mixed_changes() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("a.txt"), b"one");
    write(&root.join("d/b.txt"), b"two");
    h.scan(&folder);

    write(&root.join("c.txt"), b"three");
    h.scan(&folder);

    fs::write(root.join("a.txt"), b"one, changed").unwrap();
    h.scan(&folder);

    fs::rename(root.join("c.txt"), root.join("c2.txt")).unwrap();
    h.scan(&folder);

    fs::rename(root.join("d"), root.join("e")).unwrap();
    h.scan(&folder);

    fs::remove_dir_all(root.join("e")).unwrap();
    write(&root.join("e"), b"replacement file");
    h.scan(&folder);
}

#[test]
fn secret_files_are_listed_but_not_read_and_large_files_are_not_queued() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("id_rsa"), b"key material");
    write(&root.join("credentials.json"), b"{}");
    write(&root.join("prod.env"), b"TOKEN=1");
    write(&root.join("normal.txt"), b"fine");
    write(&root.join("edge.txt"), &vec![b'a'; MAX_TEXT_BYTES as usize]);
    write(
        &root.join("big.txt"),
        &vec![b'a'; MAX_TEXT_BYTES as usize + 1],
    );
    h.scan(&folder);

    for name in [
        "id_rsa",
        "credentials.json",
        "prod.env",
        "big.txt",
        "normal.txt",
        "edge.txt",
    ] {
        assert!(h.id_of(&root.join(name)).is_some(), "{name} is listed");
    }
    assert_eq!(
        h.text_job_names(),
        vec!["edge.txt".to_string(), "normal.txt".to_string()]
    );
}

#[test]
fn text_file_that_stops_qualifying_loses_its_index_data() {
    let h = Harness::new();
    let (root, folder) = h.root();
    let file = root.join("notes.txt");
    write(&file, b"short");
    h.scan(&folder);
    let id = h.id_of(&file).unwrap();
    h.add_section(id, "short");
    assert_eq!(h.text_job_names(), vec!["notes.txt".to_string()]);

    write(&file, &vec![b'a'; MAX_TEXT_BYTES as usize + 1]);
    let report = h.scan(&folder);
    assert_eq!(report.changed, 1);
    assert_eq!(h.id_of(&file), Some(id));
    assert_eq!(h.sections_of(id), 0);
    assert!(h.text_job_names().is_empty());
}

#[test]
fn changed_text_file_is_queued_again() {
    let h = Harness::new();
    let (root, folder) = h.root();
    let file = root.join("notes.md");
    write(&file, b"# one");
    h.scan(&folder);
    let id = h.id_of(&file).unwrap();
    h.add_section(id, "one");

    write(&file, b"# one, longer now");
    h.scan(&folder);
    assert_eq!(h.text_job_names(), vec!["notes.md".to_string()]);
    assert_eq!(h.sections_of(id), 1, "sections stay until the job reruns");
}

#[test]
fn sensitive_folder_is_refused() {
    let h = Harness::new();
    let keys = h.base.join(".ssh/work");
    fs::create_dir_all(&keys).unwrap();
    let result = h.db.write(|tx| folders::add(tx, &keys));
    match result {
        Err(Error::Invalid(message)) => assert_eq!(
            message,
            "this folder holds keys or browser data, so Spotcast will not index it"
        ),
        other => panic!(
            "expected the sensitive-folder refusal, got {:?}",
            other.err()
        ),
    }
}

/// Generates 100,000 small files in 2,000 folders and times the first and second scans.
/// Run with: cargo test --release -p spotcast-core --test scan -- --ignored --nocapture
#[test]
#[ignore = "timing run, use --release"]
fn timing_100k_files_in_2000_folders() {
    let h = Harness::new();
    let (root, folder) = h.root();
    for i in 0..2000 {
        let dir = root.join(format!("d{i:04}"));
        for j in 0..50 {
            write(&dir.join(format!("f{j:02}.txt")), b"small file body");
        }
    }

    let start = Instant::now();
    let first = h.scan(&folder);
    let first_time = start.elapsed();
    let start = Instant::now();
    let second = h.scan(&folder);
    let second_time = start.elapsed();
    println!(
        "first scan: {:.2?} (added {}), second scan: {:.2?} (unchanged {}, added {})",
        first_time, first.added, second_time, second.unchanged, second.added
    );
    assert_eq!(first.added, 102_000);
    assert_eq!(second.added, 0);
}

#[test]
fn stored_kind_that_differs_is_updated() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("a.md"), b"# hi");
    h.scan(&folder);
    let id = h.id_of(&root.join("a.md")).unwrap();
    h.db.write(|tx| {
        tx.execute("UPDATE files SET kind = 'other' WHERE id = ?1", [id])?;
        Ok(())
    })
    .unwrap();

    let report = h.scan(&folder);
    assert_eq!(report.changed, 1);
    assert_eq!(
        h.count(&format!(
            "SELECT count(*) FROM files WHERE id = {id} AND kind = 'markdown'"
        )),
        1
    );
}

#[test]
fn moved_file_is_queued_only_if_it_was_never_read() {
    let h = Harness::new();
    let (root, folder) = h.root();
    let secret = root.join("secrets.yaml");
    write(&secret, b"token: 1");
    stamp(&secret, FRACTION);
    let plain = root.join("a.txt");
    write(&plain, b"hello");
    stamp(&plain, FRACTION);
    h.scan(&folder);
    assert_eq!(h.text_job_names(), vec!["a.txt".to_string()]);
    let plain_id = h.id_of(&plain).unwrap();
    let generation = |h: &Harness| {
        h.count(&format!(
            "SELECT generation FROM jobs WHERE file_id = {plain_id}"
        ))
    };
    let plain_generation = generation(&h);

    // Secret name to an ordinary name: queued, because it was never read.
    fs::rename(&secret, root.join("app.yaml")).unwrap();
    // Ordinary name to another: keeps its id and is not queued again.
    fs::rename(&plain, root.join("b.txt")).unwrap();
    let report = h.scan(&folder);
    assert_eq!(report.moved, 2);
    assert_eq!(h.id_of(&root.join("b.txt")), Some(plain_id));
    assert_eq!(generation(&h), plain_generation);
    assert_eq!(
        h.text_job_names(),
        vec!["app.yaml".to_string(), "b.txt".to_string()]
    );
}

#[test]
fn credentials_renamed_to_text_gets_a_job_as_a_new_file() {
    let h = Harness::new();
    let (root, folder) = h.root();
    write(&root.join("credentials"), b"user=me");
    h.scan(&folder);
    assert!(h.text_job_names().is_empty());

    // A different kind, so this is an add rather than a move. It is read once.
    fs::rename(root.join("credentials"), root.join("notes.txt")).unwrap();
    h.scan(&folder);
    assert_eq!(h.text_job_names(), vec!["notes.txt".to_string()]);
}

#[test]
fn a_folder_named_snap_is_indexed_away_from_a_home_folder() {
    let h = Harness::new();
    let (root, folder) = h.root();
    // The browser-name rule is covered by the policy unit tests. Here the temp folder
    // may sit under AppData, so only the snap rule, which needs /home/<user>/snap, is
    // checked from a fixture.
    write(&root.join("snap/notes.txt"), b"x");
    h.scan(&folder);
    assert!(h.id_of(&root.join("snap/notes.txt")).is_some());
}
