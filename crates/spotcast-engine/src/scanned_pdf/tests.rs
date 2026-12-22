//! Scanned pages read one per job, with a shell script in place of the page renderer and a
//! fake reader. The reader's answer says which page it was given, from the first pixel.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spotcast_core::documents;
use spotcast_core::jobs::{self, JobKind};
use spotcast_core::queue::{Queue, Step};
use spotcast_core::scan::system_time_ns;
use spotcast_core::scanned;
use spotcast_core::{Database, PowerSource, SystemClock};
use spotcast_models::RgbImage;

use super::ScannedPdfHandler;
use crate::image_text::{SharedReader, TextReader, TextReaderSource};
use crate::pdf::{Child, LibrarySource, Limits};

/// Called with the shade of each page before its text is returned, so that a test can change
/// the database in the middle of a read.
type Hook = Arc<dyn Fn(u8) + Send + Sync>;

struct FakeReader {
    reads: Arc<Mutex<Vec<u8>>>,
    hook: Option<Hook>,
}

impl TextReader for FakeReader {
    fn read(&mut self, img: &RgbImage) -> Result<String, String> {
        let shade = img.get_pixel(0, 0)[0];
        self.reads.lock().unwrap().push(shade);
        if let Some(hook) = &self.hook {
            hook(shade);
        }
        if shade == 9 {
            return Err("the reader could not make sense of it".into());
        }
        Ok(format!("words of page {shade}"))
    }
}

/// A reader source that can be installed or not, and that remembers every read.
struct FakeSource {
    installed: AtomicBool,
    reads: Arc<Mutex<Vec<u8>>>,
    hook: Mutex<Option<Hook>>,
    loads: AtomicUsize,
}

impl FakeSource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            installed: AtomicBool::new(true),
            reads: Arc::default(),
            hook: Mutex::new(None),
            loads: AtomicUsize::new(0),
        })
    }
}

impl TextReaderSource for FakeSource {
    fn key(&self) -> &str {
        "fake-ocr/v1"
    }

    fn installed(&self) -> bool {
        self.installed.load(Ordering::SeqCst)
    }

    fn load(&self) -> Result<Box<dyn TextReader>, String> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeReader {
            reads: self.reads.clone(),
            hook: self.hook.lock().unwrap().clone(),
        }))
    }
}

struct Library(bool);

impl LibrarySource for Library {
    fn installed(&self) -> Option<PathBuf> {
        self.0.then(|| PathBuf::from("library-for-tests"))
    }
}

struct NoBattery;

impl PowerSource for NoBattery {
    fn on_battery(&self) -> bool {
        false
    }
}

/// A renderer that draws page N as a one-pixel picture whose red value is N. `body` runs
/// after the page number has been read from stdin, and may replace the output.
fn script(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("render.sh");
    let text = format!(
        "#!/bin/sh\nread PAGE\nOCT=$(printf '%03o' \"$PAGE\")\n{body}\n\
         printf '{{\"width\":1,\"height\":1}}\\n'\nprintf \"\\\\$OCT\\\\000\\\\000\"\n"
    );
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Harness {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    file_id: i64,
    folder_id: i64,
    pdf: PathBuf,
    source: Arc<FakeSource>,
    reader: Arc<SharedReader>,
    child_dir: tempfile::TempDir,
}

impl Harness {
    /// A folder with picture text on, and a PDF with these pages scanned and nothing read yet.
    fn new(scanned_pages: &[u32]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, b"the bytes of a scanned file").unwrap();
        let meta = fs::metadata(&pdf).unwrap();
        let (size, mtime) = (meta.len() as i64, system_time_ns(meta.modified().unwrap()));
        let (folder_id, file_id) = db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO folders (path, added_at, read_images) VALUES ('/f', 0, 1)",
                    [],
                )?;
                let folder = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns, content_hash) \
                     VALUES (?1, ?2, 'scan.pdf', 'pdf', ?3, ?4, x'01')",
                    (folder, pdf.display().to_string(), size, mtime),
                )?;
                let id = tx.last_insert_rowid();
                documents::store_scanned_pages(tx, id, scanned_pages)?;
                scanned::queue_after_read(tx, id)?;
                Ok((folder, id))
            })
            .unwrap();
        let source = FakeSource::new();
        let reader = Arc::new(SharedReader::new(source.clone(), Duration::from_secs(60)));
        Self {
            _dir: dir,
            db,
            file_id,
            folder_id,
            pdf,
            source,
            reader,
            child_dir: tempfile::tempdir().unwrap(),
        }
    }

    fn handler(&self, exe: PathBuf, library: bool, timeout: Duration) -> ScannedPdfHandler {
        ScannedPdfHandler::with_timeout(
            self.db.clone(),
            Arc::new(Library(library)),
            self.reader.clone(),
            Child {
                exe: Some(exe),
                limits: Limits::default(),
            },
            timeout,
        )
    }

    fn queue(&self, handler: ScannedPdfHandler) -> Queue {
        Queue::new(
            self.db.clone(),
            vec![Arc::new(handler) as Arc<dyn spotcast_core::queue::JobHandler>],
            Arc::new(NoBattery),
            Arc::new(SystemClock),
        )
        .unwrap()
    }

    /// Runs the queue until nothing is due, and returns how many batches ran.
    fn drain(&self, queue: &Queue) -> usize {
        let mut ran = 0;
        for _ in 0..50 {
            match queue.run_once().unwrap() {
                Step::Ran { .. } => ran += 1,
                _ => return ran,
            }
        }
        panic!("the queue did not settle");
    }

    fn count(&self, sql: &str) -> i64 {
        self.db
            .reader()
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn text(&self, sql: &str) -> String {
        self.db
            .reader()
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn reads(&self) -> Vec<u8> {
        self.source.reads.lock().unwrap().clone()
    }

    /// The OCR text of each page, as "page:text", in page order.
    fn ocr_pages(&self) -> String {
        self.text(
            "SELECT coalesce(group_concat(p || ':' || t, ' | '), '') FROM \
               (SELECT page AS p, text AS t FROM sections WHERE ocr = 1 ORDER BY page)",
        )
    }
}

#[test]
fn pages_are_read_one_per_job_and_keep_their_page_numbers() {
    let h = Harness::new(&[2, 3]);
    let child = script(h.child_dir.path(), "");
    let queue = h.queue(h.handler(child, true, Duration::from_secs(10)));
    // Two pages: the first run saves page 2 and waits, the second saves page 3 and finishes.
    assert_eq!(h.drain(&queue), 2);
    assert_eq!(h.reads(), vec![2, 3]);
    assert_eq!(h.ocr_pages(), "2:words of page 2 | 3:words of page 3");
    assert_eq!(
        h.count("SELECT count(*) FROM scanned_pages WHERE engine = 'fake-ocr/v1'"),
        2
    );
    assert_eq!(
        h.count("SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
        0
    );
    // The OCR text is embedded, once.
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'embed'"), 1);
}

#[test]
fn a_restart_goes_on_from_the_first_page_not_yet_read() {
    let h = Harness::new(&[1, 2, 3]);
    let child = script(h.child_dir.path(), "");
    let first = h.queue(h.handler(child.clone(), true, Duration::from_secs(10)));
    assert!(matches!(
        first.run_once().unwrap(),
        Step::Ran { jobs: 1, .. }
    ));
    assert_eq!(h.reads(), vec![1]);
    // The engine stops and starts again, with a new reader.
    drop(first);
    let source = FakeSource::new();
    let reader = Arc::new(SharedReader::new(source.clone(), Duration::from_secs(60)));
    let handler = ScannedPdfHandler::with_timeout(
        h.db.clone(),
        Arc::new(Library(true)),
        reader,
        Child {
            exe: Some(child),
            limits: Limits::default(),
        },
        Duration::from_secs(10),
    );
    let second = h.queue(handler);
    h.drain(&second);
    assert_eq!(
        *source.reads.lock().unwrap(),
        vec![2, 3],
        "page 1 is not read again"
    );
    assert_eq!(
        h.ocr_pages(),
        "1:words of page 1 | 2:words of page 2 | 3:words of page 3"
    );
}

#[test]
fn switching_off_while_a_page_is_read_drops_its_result_and_keeps_the_native_text() {
    let h = Harness::new(&[2, 3]);
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO sections (file_id, ord, page, text) VALUES (?1, 0, 1, 'native words')",
            [h.file_id],
        )?;
        Ok(())
    })
    .unwrap();
    // The folder is switched off while page 2 is being read.
    let db = h.db.clone();
    let folder = h.folder_id;
    *h.source.hook.lock().unwrap() = Some(Arc::new(move |shade| {
        if shade == 2 {
            db.write(|tx| scanned::clear_folder(tx, folder)).unwrap();
        }
    }));
    let child = script(h.child_dir.path(), "");
    let queue = h.queue(h.handler(child, true, Duration::from_secs(10)));
    h.drain(&queue);
    assert_eq!(h.reads(), vec![2], "nothing is read after the switch");
    assert_eq!(h.count("SELECT count(*) FROM sections WHERE ocr = 1"), 0);
    assert_eq!(
        h.count("SELECT count(*) FROM scanned_pages WHERE engine IS NULL"),
        2
    );
    assert_eq!(
        h.count("SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
        0
    );
    assert_eq!(h.text("SELECT text FROM sections"), "native words");
}

#[test]
fn a_file_changed_while_a_page_is_read_drops_the_result() {
    let h = Harness::new(&[2]);
    let db = h.db.clone();
    let file = h.file_id;
    let fired = Arc::new(AtomicBool::new(false));
    *h.source.hook.lock().unwrap() = Some(Arc::new(move |_| {
        // The scanner queues the job again while the page is read, which raises its
        // generation. This happens once.
        if !fired.swap(true, Ordering::SeqCst) {
            db.write(|tx| jobs::enqueue(tx, file, JobKind::ScannedPdf, scanned::JOB_PRIORITY))
                .unwrap();
        }
    }));
    let child = script(h.child_dir.path(), "");
    let queue = h.queue(h.handler(child, true, Duration::from_secs(10)));
    // One run: the result of the old run is dropped, and the queued job is left for a new run.
    assert!(matches!(queue.run_once().unwrap(), Step::Ran { .. }));
    assert_eq!(h.count("SELECT count(*) FROM sections WHERE ocr = 1"), 0);
    assert_eq!(
        h.count("SELECT count(*) FROM scanned_pages WHERE engine IS NULL"),
        1
    );
    assert_eq!(
        h.count("SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf' AND state = 'queued'"),
        1
    );
}

#[test]
fn a_file_that_changed_on_disk_is_not_read_and_its_job_ends() {
    let h = Harness::new(&[2]);
    fs::write(&h.pdf, b"a different and longer file than before").unwrap();
    let child = script(h.child_dir.path(), "");
    let queue = h.queue(h.handler(child, true, Duration::from_secs(10)));
    h.drain(&queue);
    assert!(h.reads().is_empty());
    assert_eq!(
        h.count("SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
        0
    );
    assert_eq!(h.count("SELECT count(*) FROM sections"), 0);
}

#[test]
fn a_page_that_cannot_be_drawn_is_marked_read_with_no_text() {
    let h = Harness::new(&[1, 2, 3]);
    let child = script(
        h.child_dir.path(),
        "if [ \"$PAGE\" = 2 ]; then printf '{\"error\":\"page\"}\\n'; exit 1; fi",
    );
    let queue = h.queue(h.handler(child, true, Duration::from_secs(10)));
    h.drain(&queue);
    assert_eq!(h.reads(), vec![1, 3]);
    assert_eq!(h.ocr_pages(), "1:words of page 1 | 3:words of page 3");
    assert_eq!(
        h.count("SELECT count(*) FROM scanned_pages WHERE engine IS NULL"),
        0
    );
    assert_eq!(
        h.count("SELECT count(*) FROM jobs WHERE kind = 'scanned_pdf'"),
        0
    );
}

#[test]
fn a_page_the_reader_cannot_read_is_marked_read_with_no_text() {
    // The fake reader fails on shade 9.
    let h = Harness::new(&[9, 4]);
    let child = script(h.child_dir.path(), "");
    let queue = h.queue(h.handler(child, true, Duration::from_secs(10)));
    h.drain(&queue);
    assert_eq!(h.ocr_pages(), "4:words of page 4");
    assert_eq!(
        h.count("SELECT count(*) FROM scanned_pages WHERE engine IS NULL"),
        0
    );
}

#[test]
fn a_renderer_that_hangs_is_killed_and_its_page_is_skipped() {
    let h = Harness::new(&[2, 3]);
    let pid_file = h.child_dir.path().join("pid");
    let child = script(
        h.child_dir.path(),
        &format!(
            "if [ \"$PAGE\" = 2 ]; then echo $$ > '{}'; exec sleep 60; fi",
            pid_file.display()
        ),
    );
    let queue = h.queue(h.handler(child, true, Duration::from_millis(400)));
    h.drain(&queue);
    assert_eq!(h.reads(), vec![3]);
    let pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "the renderer is reaped"
    );
}

#[test]
fn without_the_library_or_the_reader_the_job_waits_and_is_not_work_left() {
    let h = Harness::new(&[2]);
    let child = script(h.child_dir.path(), "");
    let queue = h.queue(h.handler(child.clone(), false, Duration::from_secs(10)));
    assert!(matches!(queue.run_once().unwrap(), Step::Idle { .. }));
    assert_eq!(h.reads(), Vec::<u8>::new());
    assert_eq!(
        h.count("SELECT count(*) FROM jobs WHERE state = 'queued'"),
        1
    );

    h.source.installed.store(false, Ordering::SeqCst);
    let queue = h.queue(h.handler(child, true, Duration::from_secs(10)));
    assert!(matches!(queue.run_once().unwrap(), Step::Idle { .. }));
    assert_eq!(queue.status().unwrap().waiting_image_text, 1);
    assert!(h.reads().is_empty());
}
