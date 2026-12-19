//! Partial scan tests. Every test works in a generated temporary folder.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::OptionalExtension;
use spotcast_core::scan::{ScanOptions, ScanOutcome, ScanReport, Scanner};
use spotcast_core::{Database, Folder, FolderState, folders};
use tempfile::TempDir;

struct Harness {
    _dir: TempDir,
    root: PathBuf,
    db: Arc<Database>,
    scanner: Scanner,
    folder: Folder,
    clock: u64,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("part-").tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(base.join("root")).unwrap();
        let db = Arc::new(Database::open(&base.join("spotcast.db")).unwrap());
        let scanner = Scanner::new(db.clone(), Arc::new(()));
        let folder = db.write(|tx| folders::add(tx, &base.join("root"))).unwrap();
        // The path as stored, which is what the scanner compares with.
        let root = PathBuf::from(&folder.path);
        Self {
            _dir: dir,
            root,
            db,
            scanner,
            folder,
            clock: 0,
        }
    }

    /// Writes a file with a time that no other write has, so that equal sizes still
    /// show as changes.
    fn write(&mut self, rel: &str, text: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        self.stamp(&path);
    }

    fn stamp(&mut self, path: &Path) {
        self.clock += 1;
        let time = UNIX_EPOCH + Duration::new(1_700_000_000 + self.clock, 123_456_700);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel).components().collect()
    }

    fn full(&self) -> ScanReport {
        self.scanner
            .scan_folder(
                &self.current(),
                &ScanOptions::default(),
                &AtomicBool::new(false),
            )
            .unwrap()
    }

    fn partial(&self, dirty: &[&str]) -> ScanReport {
        let paths: Vec<PathBuf> = dirty.iter().map(|d| self.path(d)).collect();
        self.partial_paths(&paths)
    }

    fn partial_paths(&self, paths: &[PathBuf]) -> ScanReport {
        self.scanner
            .scan_paths(
                &self.current(),
                paths,
                &ScanOptions::default(),
                &AtomicBool::new(false),
            )
            .unwrap()
    }

    fn current(&self) -> Folder {
        folders::list(&self.db.reader().unwrap())
            .unwrap()
            .into_iter()
            .find(|f| f.id == self.folder.id)
            .unwrap()
    }

    fn id_of(&self, rel: &str) -> Option<i64> {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT id FROM files WHERE path = ?1",
                [self.path(rel).to_str().unwrap()],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    fn rows(&self) -> BTreeSet<String> {
        rows_of(&self.db)
    }
}

fn changes(report: &ScanReport) -> u64 {
    report.added + report.changed + report.moved + report.removed
}

/// Every row as text: path, kind, size, time and parent path.
fn rows_of(db: &Database) -> BTreeSet<String> {
    let conn = db.reader().unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT f.path, f.kind, f.size, f.mtime_ns, p.path FROM files f \
             LEFT JOIN files p ON p.id = f.parent_id",
        )
        .unwrap();
    stmt.query_map([], |row| {
        let parent: Option<String> = row.get(4)?;
        Ok(format!(
            "{} {} {} {} {}",
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
            parent.unwrap_or_default()
        ))
    })
    .unwrap()
    .map(|r| r.unwrap())
    .collect()
}

#[test]
fn new_and_changed_files_are_found_from_their_paths() {
    let mut h = Harness::new();
    h.write("a/one.txt", "one");
    h.write("b/two.txt", "two");
    h.full();
    h.write("a/new.txt", "new");
    h.write("b/two.txt", "changed!");
    let report = h.partial(&["a/new.txt", "b/two.txt"]);
    assert_eq!((report.added, report.changed, report.removed), (1, 1, 0));
    assert!(h.id_of("a/new.txt").is_some());
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn a_new_folder_with_files_inside_is_found_completely() {
    let mut h = Harness::new();
    h.write("keep.txt", "k");
    h.full();
    for rel in ["n/x.txt", "n/deep/y.txt", "n/deep/er/z.txt"] {
        h.write(rel, rel);
    }
    // Only the top of the new tree is named.
    let report = h.partial(&["n"]);
    assert_eq!(report.added, 6);
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn folders_that_were_not_named_are_not_judged() {
    let mut h = Harness::new();
    h.write("a/x.txt", "x");
    h.write("b/y.txt", "y");
    h.full();
    fs::remove_file(h.path("a/x.txt")).unwrap();
    fs::remove_file(h.path("b/y.txt")).unwrap();
    let report = h.partial(&["b/y.txt"]);
    assert_eq!(report.removed, 1);
    assert!(h.id_of("a/x.txt").is_some(), "a was never listed");
    assert!(h.id_of("b/y.txt").is_none());
}

#[test]
fn paths_outside_the_folder_are_ignored() {
    let mut h = Harness::new();
    h.write("a.txt", "a");
    h.full();
    let outside = h.root.parent().unwrap().join("elsewhere.txt");
    let report = h.partial_paths(&[outside, h.path("../root2/x")]);
    assert_eq!(changes(&report), 0);
    assert_eq!(report.unchanged, 0);
}

#[test]
fn a_file_moved_between_listed_folders_keeps_its_id() {
    let mut h = Harness::new();
    h.write("a/doc.txt", "contents here");
    fs::create_dir_all(h.path("b/c")).unwrap();
    h.full();
    let id = h.id_of("a/doc.txt").unwrap();
    fs::rename(h.path("a/doc.txt"), h.path("b/c/doc2.txt")).unwrap();
    let report = h.partial(&["a/doc.txt", "b/c/doc2.txt"]);
    assert_eq!(report.moved, 1);
    assert_eq!(h.id_of("b/c/doc2.txt"), Some(id));
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn a_renamed_folder_keeps_the_ids_of_its_files() {
    let mut h = Harness::new();
    h.write("old/deep/f.txt", "file");
    h.write("old/g.txt", "gg");
    h.full();
    let ids = (
        h.id_of("old/deep/f.txt").unwrap(),
        h.id_of("old/g.txt").unwrap(),
    );
    fs::rename(h.path("old"), h.path("new")).unwrap();
    h.partial(&["old", "new"]);
    assert_eq!(h.id_of("new/deep/f.txt"), Some(ids.0));
    assert_eq!(h.id_of("new/g.txt"), Some(ids.1));
    assert!(h.id_of("old").is_none());
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn a_removed_folder_removes_everything_below_it() {
    let mut h = Harness::new();
    h.write("d/e/f.txt", "f");
    h.write("keep.txt", "k");
    h.full();
    fs::remove_dir_all(h.path("d")).unwrap();
    let report = h.partial(&["d/e/f.txt"]);
    assert_eq!(report.removed, 3);
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn a_file_replaced_by_a_folder_and_back() {
    let mut h = Harness::new();
    h.write("x", "plain");
    h.full();
    fs::remove_file(h.path("x")).unwrap();
    h.write("x/inside.txt", "in");
    h.partial(&["x"]);
    assert_eq!(h.rows().len(), 2);
    fs::remove_dir_all(h.path("x")).unwrap();
    h.write("x", "again");
    h.partial(&["x"]);
    assert_eq!(h.rows().len(), 1);
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn a_changed_gitignore_changes_the_rules_below_it() {
    let mut h = Harness::new();
    fs::create_dir_all(h.path("repo/.git")).unwrap();
    h.write("repo/sub/a.log", "log");
    h.write("repo/sub/b.txt", "text");
    h.full();
    assert!(h.id_of("repo/sub/a.log").is_some());
    h.write("repo/.gitignore", "*.log\n");
    h.partial(&["repo/.gitignore"]);
    assert!(h.id_of("repo/sub/a.log").is_none());
    assert!(h.id_of("repo/sub/b.txt").is_some());
    fs::remove_file(h.path("repo/.gitignore")).unwrap();
    h.partial(&["repo/.gitignore"]);
    assert!(h.id_of("repo/sub/a.log").is_some());
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn a_git_folder_that_appears_turns_the_ignore_rules_on() {
    let mut h = Harness::new();
    h.write("proj/.gitignore", "*.tmp\n");
    h.write("proj/deep/a.tmp", "t");
    h.write("proj/deep/b.txt", "b");
    h.full();
    assert!(h.id_of("proj/deep/a.tmp").is_some());
    fs::create_dir_all(h.path("proj/.git")).unwrap();
    h.partial(&["proj/.git"]);
    assert!(h.id_of("proj/deep/a.tmp").is_none());
    fs::remove_dir_all(h.path("proj/.git")).unwrap();
    h.partial(&["proj/.git"]);
    assert!(h.id_of("proj/deep/a.tmp").is_some());
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn a_cache_marker_hides_and_shows_its_folder() {
    let mut h = Harness::new();
    h.write("keep.txt", "k");
    h.write("cache/data.txt", "d");
    h.write("cache/inner/e.txt", "e");
    h.full();
    h.write(
        "cache/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55",
    );
    h.partial(&["cache/CACHEDIR.TAG"]);
    assert!(h.id_of("cache").is_none());
    assert!(h.id_of("cache/inner/e.txt").is_none());
    fs::remove_file(h.path("cache/CACHEDIR.TAG")).unwrap();
    h.partial(&["cache/CACHEDIR.TAG"]);
    assert!(h.id_of("cache/inner/e.txt").is_some());
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn a_missing_chosen_folder_is_unavailable_and_keeps_its_entries() {
    let mut h = Harness::new();
    h.write("a.txt", "a");
    h.full();
    let moved = h.root.with_file_name("gone");
    fs::rename(&h.root, &moved).unwrap();
    let report = h.partial(&["a.txt"]);
    assert_eq!(report.outcome, ScanOutcome::Unavailable);
    assert_eq!(h.current().state, FolderState::Unavailable);
    assert_eq!(h.rows().len(), 1);
}

#[test]
fn a_folder_never_scanned_is_scanned_in_full() {
    let mut h = Harness::new();
    h.write("a/b.txt", "b");
    let report = h.partial(&["a"]);
    assert_eq!(report.added, 2);
    assert_eq!(h.current().state, FolderState::Ready);
}

#[test]
fn a_second_partial_scan_writes_nothing() {
    let mut h = Harness::new();
    h.write("a/b.txt", "b");
    h.write("c/d.txt", "d");
    h.full();
    let report = h.partial(&["a/b.txt", "c"]);
    assert_eq!(changes(&report), 0);
    assert!(report.unchanged >= 2);
}

#[test]
fn a_cancelled_partial_scan_removes_nothing() {
    let mut h = Harness::new();
    h.write("a/b.txt", "b");
    h.full();
    fs::remove_file(h.path("a/b.txt")).unwrap();
    let report = h
        .scanner
        .scan_paths(
            &h.current(),
            &[h.path("a/b.txt")],
            &ScanOptions::default(),
            &AtomicBool::new(true),
        )
        .unwrap();
    assert_eq!(report.outcome, ScanOutcome::Cancelled);
    assert!(h.id_of("a/b.txt").is_some());
}

/// Small deterministic generator, so a failure can be repeated from its seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        if items.is_empty() {
            None
        } else {
            Some(&items[self.below(items.len())])
        }
    }
}

const NAMES: &[&str] = &[
    "a.txt", "b.md", "c.rs", "d.log", "e.txt", "f.bin", "g.tmp", "h.txt",
];
const DIRS: &[&str] = &["p", "q", "r", "s", "t"];

/// Lists every folder and every file below the root, as paths.
fn tree(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut dirs, mut files) = (vec![root.to_path_buf()], Vec::new());
    let mut next = 0;
    while next < dirs.len() {
        let dir = dirs[next].clone();
        next += 1;
        let mut entries: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    (dirs, files)
}

fn depth(root: &Path, path: &Path) -> usize {
    path.strip_prefix(root).unwrap().components().count()
}

/// Applies one random change and returns the paths a watcher would report for it.
fn random_change(h: &mut Harness, rng: &mut Rng, log: &mut Vec<String>) -> Vec<PathBuf> {
    let (dirs, files) = tree(&h.root);
    let shallow: Vec<&PathBuf> = dirs.iter().filter(|d| depth(&h.root, d) < 4).collect();
    let dir = (*rng.pick(&shallow).unwrap()).clone();
    let name = *rng.pick(NAMES).unwrap();
    let folder_name = *rng.pick(DIRS).unwrap();
    let kind = rng.below(16);
    log.push(format!("{kind} {} {name} {folder_name}", dir.display()));
    match kind {
        0..=2 => {
            let path = dir.join(name);
            if path.exists() {
                return vec![];
            }
            h.write(path.strip_prefix(&h.root).unwrap().to_str().unwrap(), name);
            vec![path]
        }
        3 | 4 => {
            let path = dir.join(folder_name);
            if path.exists() {
                return vec![];
            }
            fs::create_dir_all(path.join("in")).unwrap();
            let rel = path.strip_prefix(&h.root).unwrap().to_path_buf();
            h.write(rel.join(name).to_str().unwrap(), "x");
            h.write(rel.join("in").join("n.txt").to_str().unwrap(), "yy");
            folders_below(&path)
        }
        5 | 6 => {
            let Some(file) = rng.pick(&files) else {
                return vec![];
            };
            let rel = file
                .strip_prefix(&h.root)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            if rel == "keep.txt" {
                return vec![];
            }
            let text = "z".repeat(1 + rng.below(9));
            h.write(&rel, &text);
            vec![file.clone()]
        }
        7 => {
            let Some(file) = rng.pick(&files).cloned() else {
                return vec![];
            };
            if file == h.root.join("keep.txt") {
                return vec![];
            }
            fs::remove_file(&file).unwrap();
            vec![file]
        }
        8 => {
            let others: Vec<&PathBuf> = dirs.iter().filter(|d| **d != h.root).collect();
            let Some(d) = rng.pick(&others) else {
                return vec![];
            };
            fs::remove_dir_all(d).unwrap();
            vec![(*d).clone()]
        }
        9 | 10 => {
            let Some(file) = rng.pick(&files).cloned() else {
                return vec![];
            };
            let target = dir.join(format!("m{}", name));
            if file == h.root.join("keep.txt") || target.exists() {
                return vec![];
            }
            fs::rename(&file, &target).unwrap();
            vec![file, target]
        }
        11 => {
            let others: Vec<&PathBuf> = dirs.iter().filter(|d| **d != h.root).collect();
            let Some(from) = rng.pick(&others).cloned().cloned() else {
                return vec![];
            };
            let target = dir.join(format!("moved-{folder_name}"));
            if target.exists() || target.starts_with(&from) {
                return vec![];
            }
            fs::rename(&from, &target).unwrap();
            let mut touched = folders_below(&target);
            touched.push(from);
            touched
        }
        12 => {
            let path = dir.join(".gitignore");
            let patterns = ["*.log\n", "*.tmp\np/\n", "a.txt\n!b.md\n", "q\n"];
            let text = *rng.pick(&patterns).unwrap();
            h.write(path.strip_prefix(&h.root).unwrap().to_str().unwrap(), text);
            vec![path]
        }
        13 => {
            let path = dir.join(".git");
            if path.exists() {
                fs::remove_dir_all(&path).unwrap();
            } else {
                fs::create_dir(&path).unwrap();
            }
            vec![path]
        }
        14 => {
            let path = dir.join(["CACHEDIR.TAG", ".gitignore", "pyvenv.cfg"][rng.below(3)]);
            if path.exists() {
                fs::remove_file(&path).unwrap();
            } else {
                h.write(
                    path.strip_prefix(&h.root).unwrap().to_str().unwrap(),
                    "*.txt\n",
                );
            }
            vec![path]
        }
        _ => {
            // A file and a folder swap places at one path.
            let path = dir.join(name);
            if path == h.root.join("keep.txt") {
                return vec![];
            }
            if path.is_dir() {
                fs::remove_dir_all(&path).unwrap();
                h.write(
                    path.strip_prefix(&h.root).unwrap().to_str().unwrap(),
                    "now a file",
                );
            } else {
                let _ = fs::remove_file(&path);
                fs::create_dir_all(path.join("kid")).unwrap();
                h.write(
                    path.join("kid")
                        .join("k.txt")
                        .strip_prefix(&h.root)
                        .unwrap()
                        .to_str()
                        .unwrap(),
                    "kid",
                );
            }
            folders_below(&path)
        }
    }
}

/// A folder and the folders inside it. A watcher lists these again when it places
/// watches on a folder that is new at its path, so a test must name them too.
fn folders_below(path: &Path) -> Vec<PathBuf> {
    if !path.is_dir() {
        return vec![path.to_path_buf()];
    }
    tree(path).0
}

fn run_seed(seed: u64, rounds: usize) {
    let mut h = Harness::new();
    h.write("keep.txt", "keep");
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    for _ in 0..8 {
        let mut log = Vec::new();
        random_change(&mut h, &mut rng, &mut log);
    }
    h.full();
    for round in 0..rounds {
        let mut log = Vec::new();
        let mut touched = Vec::new();
        for _ in 0..=rng.below(5) {
            touched.extend(random_change(&mut h, &mut rng, &mut log));
        }
        let context = format!("seed {seed}, round {round}, changes {log:?}, touched {touched:?}");
        let report = h.partial_paths(&touched);
        if report.outcome == ScanOutcome::Emptied {
            // The rules now hide everything. Both scans keep the entries until told to
            // accept an empty folder.
            let accept = ScanOptions {
                accept_empty: true,
                ..ScanOptions::default()
            };
            let cancel = AtomicBool::new(false);
            h.scanner
                .scan_paths(&h.current(), &touched, &accept, &cancel)
                .unwrap();
        }

        let after_partial = h.rows();
        let fresh = fresh_rows(&h);
        if after_partial != fresh {
            let extra: Vec<_> = after_partial.difference(&fresh).collect();
            let missing: Vec<_> = fresh.difference(&after_partial).collect();
            panic!(
                "database differs from a fresh scan: {context}\nonly in partial: {extra:?}\nonly in fresh: {missing:?}"
            );
        }
        let report = h.full();
        assert_eq!(changes(&report), 0, "a full scan found more: {context}");
    }
}

/// What a new database holds after scanning the same tree.
fn fresh_rows(h: &Harness) -> BTreeSet<String> {
    let dir = tempfile::Builder::new().prefix("fresh-").tempdir().unwrap();
    let db = Arc::new(Database::open(&dir.path().join("fresh.db")).unwrap());
    let scanner = Scanner::new(db.clone(), Arc::new(()));
    let folder = db.write(|tx| folders::add(tx, &h.root)).unwrap();
    scanner
        .scan_folder(&folder, &ScanOptions::default(), &AtomicBool::new(false))
        .unwrap();
    rows_of(&db)
}

#[test]
fn random_changes_followed_by_partial_scans_match_a_fresh_scan() {
    for seed in 1..=12 {
        run_seed(seed, 40);
    }
}

#[test]
#[ignore = "longer run of the random test"]
fn random_changes_long_run() {
    for seed in 100..160 {
        run_seed(seed, 150);
    }
}

#[test]
fn an_excluded_folder_is_left_out_of_full_and_partial_scans() {
    let mut h = Harness::new();
    h.write("keep.txt", "k");
    h.write("x/secret.txt", "s");
    h.write("xy/kept.txt", "kept");
    h.scanner.set_excluded(vec![h.path("x")]);
    h.full();
    assert_eq!(h.id_of("x/secret.txt"), None);
    // Whole components only: "xy" is not inside "x".
    assert!(h.id_of("xy/kept.txt").is_some());

    // A new file inside the excluded folder is not found by a partial scan either.
    h.write("x/new.txt", "n");
    let report = h.partial(&["x/new.txt"]);
    assert_eq!((report.added, report.changed), (0, 0));
    assert_eq!(h.id_of("x/new.txt"), None);
    assert_eq!(changes(&h.full()), 0);
}

#[test]
fn excluding_the_only_contents_of_a_folder_is_not_an_empty_folder() {
    let mut h = Harness::new();
    h.write("x/secret.txt", "s");
    h.full();
    h.scanner.set_excluded(vec![h.path("x")]);
    let report = h.full();
    assert_eq!(report.outcome, ScanOutcome::Completed);
    assert_eq!(h.current().state, FolderState::Ready);
    assert_eq!(h.id_of("x/secret.txt"), None);
    assert_eq!(h.id_of("x"), None);
}

#[test]
fn excluding_a_folder_removes_what_was_indexed_below_it() {
    let mut h = Harness::new();
    h.write("d/e/f.txt", "f");
    h.write("keep.txt", "k");
    h.full();
    h.scanner.set_excluded(vec![h.path("d")]);
    let report = h.full();
    assert_eq!(report.removed, 3);
    assert_eq!(report.outcome, ScanOutcome::Completed);
    // Brought back: a scan indexes it again.
    h.scanner.set_excluded(Vec::new());
    h.full();
    assert!(h.id_of("d/e/f.txt").is_some());
}

#[test]
fn an_exclusion_in_another_folder_does_not_turn_off_the_empty_folder_protection() {
    let mut h = Harness::new();
    h.write("photos/a.txt", "a");
    h.full();
    // It exists, but belongs to another chosen folder.
    let elsewhere = h.root.parent().unwrap().join("other").join("build");
    fs::create_dir_all(&elsewhere).unwrap();
    h.scanner.set_excluded(vec![elsewhere]);
    // An unplugged drive reads as an empty folder.
    fs::remove_dir_all(h.path("photos")).unwrap();
    let report = h.full();
    assert_eq!(report.outcome, ScanOutcome::Emptied);
    assert!(h.id_of("photos/a.txt").is_some());
    assert_eq!(h.partial(&["photos"]).outcome, ScanOutcome::Emptied);
    assert!(h.id_of("photos/a.txt").is_some());
}
