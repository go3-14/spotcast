//! The parent side: queues a PDF job, runs the child that reads the file, and saves what it
//! found. The child is killed when it takes too long or prints too much. See decision 14.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child as Process, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use spotcast_core::documents::{self, MAX_DOCUMENT_BYTES};
use spotcast_core::queue::{ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_core::text::{self, Section};
use spotcast_core::{Database, JobKind};
use spotcast_models::ModelStore;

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
}

impl PdfHandler {
    pub fn new(db: Arc<Database>, library: Arc<dyn LibrarySource>, child: Child) -> Self {
        Self { db, library, child }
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
            return Ok(Box::new(|_| Ok(())));
        }
        match read_document(&exe, &library, path, &self.child.limits) {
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
        documents::store_scanned_pages(tx, id, &scanned)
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
    let file = File::open(path).map_err(|e| io_error(&e))?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Ok(Opened::NotRegular);
    }
    Ok(Opened::File(file))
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
) -> Result<Vec<PageText>, JobError> {
    let deadline = Instant::now() + limits.timeout;
    let mut child = Command::new(exe)
        .arg(FLAG)
        .arg(library)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| JobError::Temporary("the PDF reader could not be started".into()))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A short path fits in the pipe, so this does not wait. A child that has already
        // gone makes it fail, which is reported below.
        let _ = stdin.write_all(pdf.to_string_lossy().as_bytes());
    }
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(JobError::Temporary("the PDF reader could not be started".into()));
    };
    let (tx, rx) = mpsc::sync_channel::<Message>(64);
    let max_line = limits.max_line_bytes;
    let reader = thread::spawn(move || read_lines(stdout, max_line, &tx));

    let outcome = collect(&mut child, &rx, deadline, limits);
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

/// One line without its newline, or None at the end. A line longer than `max` is an error,
/// so a child cannot make the engine hold unbounded memory.
fn read_line_capped(reader: &mut impl BufRead, max: usize) -> io::Result<Option<Vec<u8>>> {
    let too_long = || io::Error::new(io::ErrorKind::InvalidData, "line too long");
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        if let Some(at) = available.iter().position(|b| *b == b'\n') {
            if line.len() + at > max {
                return Err(too_long());
            }
            line.extend_from_slice(&available[..at]);
            reader.consume(at + 1);
            return Ok(Some(line));
        }
        let n = available.len();
        if line.len() + n > max {
            return Err(too_long());
        }
        line.extend_from_slice(available);
        reader.consume(n);
    }
}

/// Reads the lines until `done`, the end, a failure or the deadline. Kills the child when
/// it must stop early.
fn collect(
    child: &mut Process,
    rx: &mpsc::Receiver<Message>,
    deadline: Instant,
    limits: &Limits,
) -> Result<Vec<PageText>, JobError> {
    let mut pages = Vec::new();
    let mut total = 0usize;
    let mut done = false;
    let stop = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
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
            Err(RecvTimeoutError::Timeout) => break Some(too_slow()),
            Err(RecvTimeoutError::Disconnected) => break None,
        }
    };
    if let Some(error) = stop {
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

/// Waits for the child to exit, up to the deadline. None if it did not.
fn wait_until(child: &mut Process, deadline: Instant) -> Option<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => return None,
        }
    }
}

/// Kills the child and reaps it, so that no process is left behind.
fn kill(child: &mut Process) {
    let _ = child.kill();
    let _ = child.wait();
}
