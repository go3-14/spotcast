#![allow(dead_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use spotcast_core::scan::{ScanOptions, ScanReport, Scanner};
use spotcast_core::watch::{
    EventSink, FolderWatcher, WatchBackend, WatchEvent, WatchFailure, WatchOptions,
};
use spotcast_core::{Database, Folder, FolderState, folders};
use tempfile::TempDir;

/// The longest any test waits for something to happen.
pub const LIMIT: Duration = Duration::from_secs(10);

pub struct Harness {
    pub _dir: TempDir,
    pub base: PathBuf,
    pub root: PathBuf,
    pub db: Arc<Database>,
    pub scanner: Arc<Scanner>,
    pub folder: Folder,
    pub scans: Arc<AtomicUsize>,
}

impl Harness {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("watch-").tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(base.join("root")).unwrap();
        let db = Arc::new(Database::open(&base.join("spotcast.db")).unwrap());
        let scanner = Arc::new(Scanner::new(db.clone(), Arc::new(())));
        let folder = db.write(|tx| folders::add(tx, &base.join("root"))).unwrap();
        let root = PathBuf::from(&folder.path);
        Self {
            _dir: dir,
            base,
            root,
            db,
            scanner,
            folder,
            scans: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel).components().collect()
    }

    pub fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    pub fn full_scan(&self) -> ScanReport {
        self.scanner
            .scan_folder(
                &self.folder,
                &ScanOptions::default(),
                &AtomicBool::new(false),
            )
            .unwrap()
    }

    pub fn start(&self, options: WatchOptions) -> FolderWatcher {
        let scans = self.scans.clone();
        FolderWatcher::start(
            self.db.clone(),
            self.scanner.clone(),
            Arc::new(move |_| {
                scans.fetch_add(1, Ordering::SeqCst);
            }),
            options,
        )
        .unwrap()
    }

    pub fn start_fake(&self, options: WatchOptions, fake: &Fake) -> FolderWatcher {
        self.start_fake_with(options, fake, Arc::new(|_| {}))
    }

    pub fn start_fake_with(
        &self,
        options: WatchOptions,
        fake: &Fake,
        on_scan: Arc<dyn Fn(&ScanReport) + Send + Sync>,
    ) -> FolderWatcher {
        let scans = self.scans.clone();
        let counted: Arc<dyn Fn(&ScanReport) + Send + Sync> = Arc::new(move |report| {
            scans.fetch_add(1, Ordering::SeqCst);
            on_scan(report);
        });
        FolderWatcher::start_with(
            self.db.clone(),
            self.scanner.clone(),
            counted,
            options,
            fake.factory(),
        )
        .unwrap()
    }

    /// Waits until the first scan is in the database and the watches are placed. With
    /// one watch per folder that is `per_folder` of them. Where a chosen folder is
    /// watched as a whole, one.
    pub fn wait_started(&self, watcher: &FolderWatcher, per_folder: u64) {
        let wanted = if cfg!(target_os = "linux") {
            per_folder
        } else {
            1
        };
        wait_for("the first scan and the watches", || {
            self.count() > 0 && watcher.status().watched >= wanted
        });
    }

    pub fn has(&self, rel: &str) -> bool {
        self.has_path(&self.path(rel))
    }

    pub fn has_path(&self, path: &Path) -> bool {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM files WHERE path = ?1",
                [path.to_str().unwrap()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
            > 0
    }

    pub fn count(&self) -> i64 {
        self.db
            .reader()
            .unwrap()
            .query_row("SELECT count(*) FROM files", [], |row| row.get(0))
            .unwrap()
    }

    pub fn id_of(&self, rel: &str) -> Option<i64> {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT id FROM files WHERE path = ?1",
                [self.path(rel).to_str().unwrap()],
                |row| row.get(0),
            )
            .ok()
    }

    pub fn size_of(&self, rel: &str) -> Option<i64> {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT size FROM files WHERE path = ?1",
                [self.path(rel).to_str().unwrap()],
                |row| row.get(0),
            )
            .ok()
    }

    pub fn state(&self) -> FolderState {
        folders::list(&self.db.reader().unwrap()).unwrap()[0].state
    }
}

/// Waits until the condition holds. Returns how long it took, and fails after `LIMIT`.
pub fn wait_for(what: &str, mut condition: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < LIMIT, "gave up waiting for: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
    start.elapsed()
}

/// Options for tests of the logic: short waits, and no periodic scan.
pub fn quick() -> WatchOptions {
    WatchOptions {
        quiet: Duration::from_millis(40),
        max_delay: Duration::from_millis(200),
        rescan_every: Duration::from_secs(3600),
        retry_unavailable: Duration::from_secs(3600),
        scan: ScanOptions::default(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Watch(PathBuf),
    Unwatch(PathBuf),
}

type WatchHook = Box<dyn FnMut(&Path) + Send>;

/// A backend that places no real watches. Tests send its events by hand.
pub struct FakeState {
    sink: Mutex<Option<EventSink>>,
    pub ops: Mutex<Vec<Op>>,
    pub watched: Mutex<BTreeSet<PathBuf>>,
    pub limit: AtomicUsize,
    pub swallow: AtomicBool,
    pub per_folder: AtomicBool,
    pub on_watch: Mutex<Option<WatchHook>>,
}

#[derive(Clone)]
pub struct Fake(pub Arc<FakeState>);

impl Fake {
    pub fn new() -> Self {
        Fake(Arc::new(FakeState {
            sink: Mutex::new(None),
            ops: Mutex::new(Vec::new()),
            watched: Mutex::new(BTreeSet::new()),
            limit: AtomicUsize::new(usize::MAX),
            swallow: AtomicBool::new(false),
            per_folder: AtomicBool::new(true),
            on_watch: Mutex::new(None),
        }))
    }

    pub fn factory(&self) -> spotcast_core::watch::BackendFactory {
        let state = self.0.clone();
        Box::new(move |sink| {
            *state.sink.lock().unwrap() = Some(sink);
            Ok(Box::new(FakeBackend(state)) as Box<dyn WatchBackend>)
        })
    }

    pub fn send(&self, event: WatchEvent) {
        if self.0.swallow.load(Ordering::SeqCst) {
            return;
        }
        let sink = self.0.sink.lock().unwrap().clone().unwrap();
        sink(event);
    }

    pub fn changed(&self, path: &Path) {
        self.send(WatchEvent::Changed(path.to_path_buf()));
    }

    pub fn gone(&self, path: &Path) {
        self.send(WatchEvent::Gone(path.to_path_buf()));
    }

    pub fn is_watched(&self, path: &Path) -> bool {
        self.0.watched.lock().unwrap().contains(path)
    }

    pub fn watch_count(&self) -> usize {
        self.0.watched.lock().unwrap().len()
    }

    pub fn ops(&self) -> Vec<Op> {
        self.0.ops.lock().unwrap().clone()
    }

    pub fn set_hook(&self, hook: impl FnMut(&Path) + Send + 'static) {
        *self.0.on_watch.lock().unwrap() = Some(Box::new(hook));
    }
}

struct FakeBackend(Arc<FakeState>);

impl WatchBackend for FakeBackend {
    fn per_folder(&self) -> bool {
        self.0.per_folder.load(Ordering::SeqCst)
    }

    fn watch(&mut self, path: &Path) -> Result<(), WatchFailure> {
        if let Some(hook) = self.0.on_watch.lock().unwrap().as_mut() {
            hook(path);
        }
        let mut watched = self.0.watched.lock().unwrap();
        if watched.len() >= self.0.limit.load(Ordering::SeqCst) {
            return Err(WatchFailure::LimitReached);
        }
        if !path.is_dir() {
            return Err(WatchFailure::Missing);
        }
        watched.insert(path.to_path_buf());
        self.0
            .ops
            .lock()
            .unwrap()
            .push(Op::Watch(path.to_path_buf()));
        Ok(())
    }

    fn unwatch(&mut self, path: &Path) {
        self.0.watched.lock().unwrap().remove(path);
        self.0
            .ops
            .lock()
            .unwrap()
            .push(Op::Unwatch(path.to_path_buf()));
    }
}
