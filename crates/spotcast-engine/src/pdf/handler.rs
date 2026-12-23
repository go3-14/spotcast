//! The parent side: queues a PDF job, runs the child that reads the file, and saves what it
//! found. The child is killed when it takes too long or prints too much. See decision 14.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Child as Process;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use spotcast_core::documents::{self, MAX_DOCUMENT_BYTES};
use spotcast_core::queue::Stopping;
use spotcast_core::queue::{ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_core::scanned;
use spotcast_core::text::{self, Section};
use spotcast_core::{Database, JobKind};
use spotcast_models::ModelStore;

use super::process::{GaveUp, kill, read_line_capped, receive, spawn, wait_until};
use super::protocol::{ERR_DAMAGED, ERR_ENCRYPTED, ERR_LIBRARY, FLAG, Line};

const HASH_BUF: usize = 64 * 1024;

/// Where the PDF library is, if it is installed. Tests use a fake.
pub trait LibrarySource: Send + Sync {
    /// The library's path if it is installed and verified. Never downloads.
    fn installed(&self) -> Option<PathBuf>;
}

/// The library in the models folder: the engine's own, or the one tests choose.
pub struct StoreLibrary {
    /// None means the default location.
    models_dir: Option<PathBuf>,
}

impl StoreLibrary {
    pub fn new(models_dir: Option<PathBuf>) -> Self {
        Self { models_dir }
    }
}

impl LibrarySource for StoreLibrary {
    fn installed(&self) -> Option<PathBuf> {
        let store = match &self.models_dir {
            Some(dir) => ModelStore::at(dir),
            None => ModelStore::default_location().ok()?,
        };
        store.installed_pdfium()
    }
}

/// The program that is run as the child, and the limits on it.
#[derive(Debug, Clone)]
pub struct Child {
    /// None if the engine's own program cannot be found. Jobs then wait and retry.
    pub exe: Option<PathBuf>,
    pub limits: Limits,
}

impl Child {
    /// The running program, which is `spotcastd` itself.
    pub fn current() -> Self {
        Self {
            exe: std::env::current_exe().ok(),
            limits: Limits::default(),
        }
    }
}

/// The limits on reading one PDF. Tests make them small.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Time for one file, from start to exit. The child is killed after it.
    pub timeout: Duration,
    /// Text kept from one file, in bytes, over all its pages.
    pub max_text_bytes: usize,
    /// The longest line the child may print, in bytes.
    pub max_line_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(120),
            max_text_bytes: 32 * 1024 * 1024,
            max_line_bytes: 8 * 1024 * 1024,
        }
    }
}

/// Runs PDF jobs, one file at a time.
pub struct PdfHandler {
    db: Arc<Database>,
    library: Arc<dyn LibrarySource>,
    child: Child,
    stop: Stopping,
}

impl PdfHandler {
    /// Makes the handler give up its slow work when `stop` is set.
    pub fn with_stop(mut self, stop: Stopping) -> Self {
        self.stop = stop;
        self
    }

    pub fn new(db: Arc<Database>, library: Arc<dyn LibrarySource>, child: Child) -> Self {
        Self {
            db,
            library,
            child,
            stop: Stopping::default(),
        }
    }

    fn process(&self, job: &ClaimedJob) -> Result<SaveFn, JobError> {
        let id = job.file.id;
        let path = Path::new(&job.file.path);
        let Some(library) = self.library.installed() else {
            return Err(JobError::Temporary(NO_LIBRARY.into()));
        };
        let Some(exe) = self.child.exe.clone() else {
            return Err(JobError::Temporary(NO_CHILD.into()));
        };
        let file = match open_regular(path)? {
            Opened::Gone => return Ok(Box::new(|_| Ok(()))),
            Opened::NotRegular => return Ok(clear(id)),
            Opened::File(file) => file,
        };
        let hash = match hash_file(file) {
            Ok(hash) => hash,
            Err(e) => return Err(io_error(&e)),
        };
        if self.stored_hash(id)?.as_deref() == Some(hash.as_slice()) {
            // The contents did not change, so there is no text to read. A job for the
            // scanned pages may have stopped because the file was touched; queue it again if
            // pages are still unread.
            return Ok(Box::new(move |tx| scanned::requeue_unread(tx, id)));
        }
        match read_document(&exe, &library, path, &self.child.limits, &self.stop) {
            Ok(pages) => Ok(save(id, hash, pages)),
            Err(error) => {
                // The file was opened, so what was read before is no longer right.
                if let JobError::Permanent(_) = error {
                    let _ = self.db.write(|tx| text::clear(tx, id));
                }
                Err(error)
            }
        }
    }

    fn stored_hash(&self, id: i64) -> Result<Option<Vec<u8>>, JobError> {
        let conn = self
            .db
            .reader()
            .map_err(|_| JobError::Temporary("the index could not be read".into()))?;
        conn.query_row(
            "SELECT content_hash FROM files WHERE id = ?1",
            [id],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .map_err(|_| JobError::Temporary("the index could not be read".into()))
    }
}

const NO_LIBRARY: &str = "the PDF library is not installed; run `spotcast documents setup`";
const NO_CHILD: &str = "the PDF reader could not be found";

impl JobHandler for PdfHandler {
    fn kind(&self) -> JobKind {
        JobKind::Pdf
    }

    fn ready(&self) -> bool {
        self.library.installed().is_some()
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<Result<SaveFn, JobError>> {
        jobs.iter().map(|job| self.process(job)).collect()
    }
}

/// A save that leaves the file with no text, which is what an unreadable file gets.
fn clear(id: i64) -> SaveFn {
    Box::new(move |tx| text::clear(tx, id))
}

fn save(id: i64, hash: Vec<u8>, pages: Vec<PageText>) -> SaveFn {
    let mut sections: Vec<Section> = Vec::new();
    let mut scanned = Vec::new();
    for page in pages {
        sections.extend(text::document_sections(Some(page.number), None, &page.text));
        if page.scanned {
            scanned.push(page.number);
        }
    }
    Box::new(move |tx| {
        text::store(tx, id, Some(&hash), &sections)?;
        documents::store_scanned_pages(tx, id, &scanned)?;
        scanned::queue_after_read(tx, id)
    })
}

fn io_error(e: &io::Error) -> JobError {
    match e.kind() {
        io::ErrorKind::NotFound => JobError::Temporary("the file could not be read".into()),
        io::ErrorKind::PermissionDenied => {
            JobError::Permanent("the file cannot be read: permission denied".into())
        }
        kind => JobError::Temporary(format!("the file could not be read ({kind:?})")),
    }
}

/// What opening the file found.
enum Opened {
    Gone,
    /// Not a regular file, or too big for documents. Its old text is removed.
    NotRegular,
    File(File),
}

/// Checks the metadata before the file is opened, as the text reader does, so that a named
/// pipe or device is never opened.
fn open_regular(path: &Path) -> Result<Opened, JobError> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Opened::Gone),
        Err(e) => return Err(io_error(&e)),
    };
    if !meta.is_file() || meta.len() > MAX_DOCUMENT_BYTES {
        return Ok(Opened::NotRegular);
    }
    // The open itself cannot block on a pipe that replaced the file since the check above.
    match spotcast_platform::regular::open_regular(path) {
        Ok(file) => Ok(Opened::File(file)),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => Ok(Opened::NotRegular),
        Err(e) => Err(io_error(&e)),
    }
}

/// The SHA-256 of the file, read in pieces so that it is never held whole in memory.
fn hash_file(mut file: File) -> io::Result<Vec<u8>> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_vec())
}

/// One page of text, as the child found it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PageText {
    pub number: u32,
    pub text: String,
    pub scanned: bool,
}

/// Runs the child on one file and collects its pages. Errors never contain the path.
fn read_document(
    exe: &Path,
    library: &Path,
    pdf: &Path,
    limits: &Limits,
    stop: &Stopping,
) -> Result<Vec<PageText>, JobError> {
    // Paths are kept as text, so a name that is not text cannot be sent to the child.
    let Some(pdf_text) = pdf.to_str() else {
        return Err(JobError::Permanent(
            "the file name is not valid text".into(),
        ));
    };
    let deadline = Instant::now() + limits.timeout;
    let args: [&OsStr; 2] = [OsStr::new(FLAG), library.as_os_str()];
    let mut child = spawn(exe, &args, pdf_text.as_bytes())
        .map_err(|_| JobError::Temporary("the PDF reader could not be started".into()))?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(JobError::Temporary(
            "the PDF reader could not be started".into(),
        ));
    };
    let (tx, rx) = mpsc::sync_channel::<Message>(64);
    let max_line = limits.max_line_bytes;
    let reader = thread::spawn(move || read_lines(stdout, max_line, &tx));

    let outcome = collect(&mut child, &rx, deadline, limits, stop);
    // Ends the reader: it stops at its next send, or when the pipe closes.
    drop(rx);
    let _ = reader.join();
    outcome
}

/// What the reader thread sends.
enum Message {
    Line(Vec<u8>),
    /// The child closed its output.
    End,
    /// A line was too long, or the output could not be read.
    Broken,
}

/// Reads the child's output lines, each at most `max` bytes.
fn read_lines(stdout: impl Read, max: usize, tx: &mpsc::SyncSender<Message>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let message = match read_line_capped(&mut reader, max) {
            Ok(Some(line)) => Message::Line(line),
            Ok(None) => Message::End,
            Err(_) => Message::Broken,
        };
        let stop = !matches!(message, Message::Line(_));
        if tx.send(message).is_err() || stop {
            return;
        }
    }
}

/// Reads the lines until `done`, the end, a failure or the deadline. Kills the child when
/// it must stop early.
fn collect(
    child: &mut Process,
    rx: &mpsc::Receiver<Message>,
    deadline: Instant,
    limits: &Limits,
    stop: &Stopping,
) -> Result<Vec<PageText>, JobError> {
    let mut pages = Vec::new();
    let mut total = 0usize;
    let mut done = false;
    let failure = loop {
        match receive(rx, deadline, stop) {
            Ok(Message::Line(bytes)) => match serde_json::from_slice::<Line>(&bytes) {
                Ok(line) => {
                    if let Some(error) = line.error {
                        break Some(error_for(&error));
                    }
                    if line.done == Some(true) {
                        done = true;
                        break None;
                    }
                    match (line.page, line.text, line.scanned) {
                        (Some(number), Some(text), Some(scanned)) => {
                            total += text.len();
                            if total > limits.max_text_bytes {
                                break Some(too_much_text());
                            }
                            pages.push(PageText {
                                number,
                                text,
                                scanned,
                            });
                        }
                        _ => break Some(unsafe_read()),
                    }
                }
                Err(_) => break Some(unsafe_read()),
            },
            Ok(Message::End) => break None,
            Ok(Message::Broken) => break Some(unsafe_read()),
            Err(GaveUp::Stopped) => break Some(JobError::Stopped),
            Err(GaveUp::TooLate) => break Some(too_slow()),
            Err(GaveUp::Closed) => break None,
        }
    };
    if let Some(error) = failure {
        kill(child);
        return Err(error);
    }
    // The output is complete. The child must now exit within the time left.
    let status = wait_until(child, deadline);
    match status {
        Some(status) if status.success() && done => Ok(pages),
        Some(_) => Err(unsafe_read()),
        None => {
            kill(child);
            Err(too_slow())
        }
    }
}

fn error_for(code: &str) -> JobError {
    match code {
        ERR_ENCRYPTED => JobError::Permanent("the PDF is protected by a password".into()),
        ERR_DAMAGED => JobError::Permanent("the PDF is damaged and cannot be read".into()),
        ERR_LIBRARY => JobError::Temporary("the PDF library could not be loaded".into()),
        _ => unsafe_read(),
    }
}

fn too_slow() -> JobError {
    JobError::Permanent("the PDF took too long to read".into())
}

fn too_much_text() -> JobError {
    JobError::Permanent("the PDF has too much text to index".into())
}

fn unsafe_read() -> JobError {
    JobError::Permanent("the PDF could not be read safely".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    use spotcast_core::queue::{Queue, Step};
    use spotcast_core::{PowerSource, SystemClock, jobs};

    struct NoBattery;

    impl PowerSource for NoBattery {
        fn on_battery(&self) -> bool {
            false
        }
    }

    /// Says the library is always there, or never.
    struct Library(bool);

    impl LibrarySource for Library {
        fn installed(&self) -> Option<PathBuf> {
            self.0.then(|| PathBuf::from("library-for-tests"))
        }
    }

    /// A child that is a shell script. `body` runs in place of the reader; `pid` is written
    /// to a file first, so that tests can see whether the process is still there.
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// True once the process has exited and been reaped.
    fn gone(pid: u32) -> bool {
        !Path::new(&format!("/proc/{pid}")).exists()
    }

    fn pid_of(dir: &Path, name: &str) -> u32 {
        let text = fs::read_to_string(dir.join(name)).unwrap();
        text.trim().parse().unwrap()
    }

    struct Harness {
        dir: tempfile::TempDir,
        db: Arc<Database>,
    }

    impl Harness {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
            db.write(|tx| {
                tx.execute("INSERT INTO folders (path, added_at) VALUES ('f', 0)", [])?;
                Ok(())
            })
            .unwrap();
            Self { dir, db }
        }

        /// Writes a file with these bytes and queues it as a PDF. Returns its id.
        fn pdf(&self, name: &str, bytes: &[u8]) -> i64 {
            let path = self.dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            self.db
                .write(|tx| {
                    tx.execute(
                        "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                         VALUES (1, ?1, ?2, 'pdf', ?3, 1)",
                        (path.display().to_string(), name, bytes.len() as i64),
                    )?;
                    let id = tx.last_insert_rowid();
                    jobs::enqueue(tx, id, JobKind::Pdf, 0)?;
                    Ok(id)
                })
                .unwrap()
        }

        fn requeue(&self, id: i64) {
            self.db
                .write(|tx| jobs::enqueue(tx, id, JobKind::Pdf, 0))
                .unwrap();
        }

        fn handler(&self, library: bool, exe: Option<PathBuf>, limits: Limits) -> PdfHandler {
            PdfHandler::new(
                self.db.clone(),
                Arc::new(Library(library)),
                Child { exe, limits },
            )
        }

        fn queue(&self, handler: PdfHandler) -> Queue {
            Queue::new(
                self.db.clone(),
                vec![Arc::new(handler) as Arc<dyn JobHandler>],
                Arc::new(NoBattery),
                Arc::new(SystemClock),
            )
            .unwrap()
        }

        fn run(&self, handler: PdfHandler) -> Step {
            let queue = self.queue(handler);
            queue.run_once().unwrap()
        }

        fn count(&self, sql: &str) -> i64 {
            self.db
                .reader()
                .unwrap()
                .query_row(sql, [], |r| r.get(0))
                .unwrap()
        }

        /// The state and the last error of the PDF job. None once it has succeeded, because
        /// a finished job is deleted.
        fn job(&self) -> Option<(String, String)> {
            self.db
                .reader()
                .unwrap()
                .query_row(
                    "SELECT state, coalesce(last_error, '') FROM jobs WHERE kind = 'pdf'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok()
        }
    }

    fn limits(timeout_ms: u64, text: usize, line: usize) -> Limits {
        Limits {
            timeout: Duration::from_millis(timeout_ms),
            max_text_bytes: text,
            max_line_bytes: line,
        }
    }

    const GOOD: &str = r#"printf '%s\n' '{"page":1,"text":"first page words","scanned":false}' '{"page":2,"text":"","scanned":true}' '{"page":3,"text":"third page","scanned":false}' '{"done":true}'"#;

    #[test]
    fn pages_are_saved_with_their_numbers_and_scanned_pages_listed() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        let exe = script(child_dir.path(), "good.sh", GOOD);
        let id = h.pdf("a.pdf", b"bytes of a pdf");
        let handler = h.handler(true, Some(exe), Limits::default());
        assert!(matches!(h.run(handler), Step::Ran { jobs: 1, .. }));
        assert_eq!(h.job(), None);
        let pages: String =
            h.db.reader()
                .unwrap()
                .query_row(
                    "SELECT group_concat(page || ':' || text, ' | ') FROM \
                   (SELECT page, text FROM sections WHERE file_id = ?1 ORDER BY ord)",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
        assert_eq!(pages, "1:first page words | 3:third page");
        assert_eq!(
            h.count(&format!(
                "SELECT count(*) FROM scanned_pages WHERE file_id = {id} AND page = 2"
            )),
            1
        );
        assert_eq!(h.count("SELECT count(*) FROM scanned_pages"), 1);
    }

    #[test]
    fn an_unchanged_file_is_not_read_again() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        let counter = child_dir.path().join("runs");
        let exe = script(
            child_dir.path(),
            "count.sh",
            &format!("echo x >> '{}'\n{GOOD}", counter.display()),
        );
        let id = h.pdf("a.pdf", b"bytes of a pdf");
        h.run(h.handler(true, Some(exe.clone()), Limits::default()));
        h.requeue(id);
        assert!(matches!(
            h.run(h.handler(true, Some(exe), Limits::default())),
            Step::Ran { .. }
        ));
        assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 1);
        assert_eq!(h.job(), None);
    }

    /// Each way the child can fail, with the reason the user sees and whether it is retried.
    #[test]
    fn every_failure_says_why_and_removes_the_old_text() {
        let cases: [(&str, &str, Option<&str>); 6] = [
            (
                "encrypted",
                r#"printf '%s\n' '{"error":"encrypted"}'; exit 1"#,
                Some("the PDF is protected by a password"),
            ),
            (
                "damaged",
                r#"printf '%s\n' '{"error":"damaged"}'; exit 1"#,
                Some("the PDF is damaged and cannot be read"),
            ),
            (
                "library",
                r#"printf '%s\n' '{"error":"library"}'; exit 1"#,
                None,
            ),
            (
                "silent exit",
                "exit 3",
                Some("the PDF could not be read safely"),
            ),
            (
                "unknown error",
                r#"printf '%s\n' '{"error":"other"}'; exit 1"#,
                Some("the PDF could not be read safely"),
            ),
            (
                "bad line",
                "printf 'not json\\n'; exit 0",
                Some("the PDF could not be read safely"),
            ),
        ];
        for (name, body, reason) in cases {
            let h = Harness::new();
            let child_dir = tempfile::tempdir().unwrap();
            let good = script(child_dir.path(), "good.sh", GOOD);
            let bad = script(child_dir.path(), "bad.sh", body);
            let id = h.pdf("a.pdf", b"first version of the file");
            h.run(h.handler(true, Some(good), Limits::default()));
            assert!(
                h.count("SELECT count(*) FROM sections") > 0,
                "{name}: text was saved"
            );
            // The file changes, so the child runs again and fails.
            fs::write(h.dir.path().join("a.pdf"), b"second version of the file").unwrap();
            h.requeue(id);
            h.run(h.handler(true, Some(bad), Limits::default()));
            let (state, error) = h.job().unwrap();
            match reason {
                Some(reason) => {
                    assert_eq!(state, "failed", "{name}");
                    assert_eq!(error, reason, "{name}");
                    assert_eq!(
                        h.count("SELECT count(*) FROM sections"),
                        0,
                        "{name}: old text removed"
                    );
                    assert_eq!(h.count("SELECT count(*) FROM scanned_pages"), 0, "{name}");
                    assert_eq!(
                        h.count("SELECT count(*) FROM files WHERE content_hash IS NULL"),
                        1,
                        "{name}: hash cleared so a later run reads it"
                    );
                }
                None => {
                    // A missing library is not the file's fault: the old text stays.
                    assert_eq!(state, "queued", "{name}");
                    assert_eq!(error, "the PDF library could not be loaded", "{name}");
                    assert!(
                        h.count("SELECT count(*) FROM sections") > 0,
                        "{name}: text kept"
                    );
                }
            }
            assert!(
                !error.contains("a.pdf"),
                "{name}: errors never name the file"
            );
        }
    }

    #[test]
    fn a_child_that_hangs_is_killed_and_the_file_fails() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        // `exec` makes the shell itself become the sleeper, so the process killed is the one
        // that was started.
        let exe = script(
            child_dir.path(),
            "hang.sh",
            &format!(
                "echo $$ > '{}/pid'\nexec sleep 60",
                child_dir.path().display()
            ),
        );
        h.pdf("a.pdf", b"pdf bytes");
        h.run(h.handler(true, Some(exe), limits(400, 1 << 20, 1 << 20)));
        let (state, error) = h.job().unwrap();
        assert_eq!(state, "failed");
        assert_eq!(error, "the PDF took too long to read");
        let pid = pid_of(child_dir.path(), "pid");
        assert!(gone(pid), "the child is not left running");
    }

    #[test]
    fn a_child_that_crashes_fails_the_file_safely() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        let exe = script(child_dir.path(), "crash.sh", "kill -9 $$");
        h.pdf("a.pdf", b"pdf bytes");
        h.run(h.handler(true, Some(exe), Limits::default()));
        assert_eq!(
            h.job(),
            Some((
                "failed".to_string(),
                "the PDF could not be read safely".to_string()
            ))
        );
    }

    #[test]
    fn a_child_that_floods_its_output_is_killed_at_the_text_limit() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        let exe = script(
            child_dir.path(),
            "flood.sh",
            &format!(
                "echo $$ > '{}/pid'\nexec yes '{{\"page\":1,\"text\":\"xxxxxxxxxxxxxxxx\",\"scanned\":false}}'",
                child_dir.path().display()
            ),
        );
        h.pdf("a.pdf", b"pdf bytes");
        h.run(h.handler(true, Some(exe), limits(10_000, 1000, 1 << 20)));
        assert_eq!(
            h.job(),
            Some((
                "failed".to_string(),
                "the PDF has too much text to index".to_string()
            ))
        );
        assert!(gone(pid_of(child_dir.path(), "pid")));
    }

    #[test]
    fn a_child_that_prints_one_endless_line_is_killed() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        let exe = script(
            child_dir.path(),
            "endless.sh",
            &format!(
                "echo $$ > '{}/pid'\nexec head -c 10000000 /dev/zero",
                child_dir.path().display()
            ),
        );
        h.pdf("a.pdf", b"pdf bytes");
        h.run(h.handler(true, Some(exe), limits(10_000, 1 << 30, 4096)));
        assert_eq!(
            h.job(),
            Some((
                "failed".to_string(),
                "the PDF could not be read safely".to_string()
            ))
        );
        assert!(gone(pid_of(child_dir.path(), "pid")));
    }

    #[test]
    fn without_the_library_the_job_waits_blocked_and_runs_once_it_is_there() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        let exe = script(child_dir.path(), "good.sh", GOOD);
        h.pdf("a.pdf", b"pdf bytes");
        let queue = h.queue(h.handler(false, Some(exe.clone()), Limits::default()));
        assert!(matches!(queue.run_once().unwrap(), Step::Idle { .. }));
        let status = queue.status().unwrap();
        assert_eq!((status.waiting, status.blocked), (0, 1));
        assert_eq!(h.job(), Some(("queued".to_string(), String::new())));

        // The library arrives: the same queue, with a handler that now sees it, runs the job.
        let queue = h.queue(h.handler(true, Some(exe), Limits::default()));
        queue.wake();
        assert!(matches!(
            queue.run_once().unwrap(),
            Step::Ran { jobs: 1, .. }
        ));
        assert_eq!(h.job(), None);
    }

    #[test]
    fn a_file_that_became_a_directory_loses_its_text() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        let exe = script(child_dir.path(), "good.sh", GOOD);
        let id = h.pdf("a.pdf", b"pdf bytes");
        h.run(h.handler(true, Some(exe.clone()), Limits::default()));
        assert!(h.count("SELECT count(*) FROM sections") > 0);
        let path = h.dir.path().join("a.pdf");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        h.requeue(id);
        h.run(h.handler(true, Some(exe), Limits::default()));
        assert_eq!(h.count("SELECT count(*) FROM sections"), 0);
    }

    /// Stops the worker while a child that sleeps is reading, as the engine does.
    #[test]
    fn a_stop_kills_a_slow_reader_at_once_and_costs_no_attempt() {
        let h = Harness::new();
        h.pdf("a.pdf", b"one");
        let child_dir = tempfile::tempdir().unwrap();
        let body = format!(
            "echo $$ > {}/pid\nexec sleep 60",
            child_dir.path().display()
        );
        let exe = script(child_dir.path(), "slow.sh", &body);
        let stop = Stopping::default();
        let handler = h
            .handler(true, Some(exe), limits(20_000, 1 << 20, 1 << 16))
            .with_stop(stop.clone());
        let queue = Arc::new(h.queue(handler));
        let worker = queue.start().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !fs::read_to_string(child_dir.path().join("pid")).is_ok_and(|s| s.ends_with('\n')) {
            assert!(Instant::now() < deadline, "the reader never started");
            thread::sleep(Duration::from_millis(5));
        }
        let asked = Instant::now();
        stop.set();
        worker.stop();
        assert!(
            asked.elapsed() < Duration::from_secs(5),
            "{:?}",
            asked.elapsed()
        );
        assert!(gone(pid_of(child_dir.path(), "pid")));
        assert_eq!(h.job(), Some(("queued".into(), String::new())));
        assert_eq!(h.count("SELECT attempts + not_before FROM jobs"), 0);
    }

    /// A PDF is replaced by a named pipe after it was read. The job ends without waiting
    /// for a writer, the old text goes, and the next PDF is read.
    #[test]
    fn a_pipe_that_replaced_a_pdf_ends_its_job_and_the_next_is_read() {
        let h = Harness::new();
        let child_dir = tempfile::tempdir().unwrap();
        let exe = script(child_dir.path(), "good.sh", GOOD);
        let id = h.pdf("a.pdf", b"pdf bytes");
        h.run(h.handler(true, Some(exe.clone()), Limits::default()));
        assert!(h.count("SELECT count(*) FROM sections") > 0);
        let path = h.dir.path().join("a.pdf");
        fs::remove_file(&path).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        h.requeue(id);
        let next = h.pdf("b.pdf", b"other pdf bytes");
        let (tx, rx) = std::sync::mpsc::channel();
        let db = h.db.clone();
        let handler = PdfHandler::new(
            db.clone(),
            Arc::new(Library(true)),
            Child {
                exe: Some(exe),
                limits: Limits::default(),
            },
        );
        std::thread::spawn(move || {
            let queue = Queue::new(
                db,
                vec![Arc::new(handler) as Arc<dyn JobHandler>],
                Arc::new(NoBattery),
                Arc::new(SystemClock),
            )
            .unwrap();
            while let Ok(Step::Ran { .. }) = queue.run_once() {}
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("the job waited for the pipe");
        assert_eq!(
            h.count(&format!(
                "SELECT count(*) FROM sections WHERE file_id = {id}"
            )),
            0
        );
        assert!(
            h.count(&format!(
                "SELECT count(*) FROM sections WHERE file_id = {next}"
            )) > 0
        );
        assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'pdf'"), 0);
    }
}
