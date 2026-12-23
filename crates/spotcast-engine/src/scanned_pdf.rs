//! Text of scanned PDF pages, read by OCR. One job is one page: the lowest page that has not
//! been read with the current reader. The page is drawn by a child program (see `pdf/render.rs`)
//! and read with the shared reader. Its text is saved, with its page number, in one transaction
//! that first checks the job still stands. The job then goes back to the queue, so a restart
//! goes on from the first page not yet read. See "Scanned pages" in `docs/ENGINE.md`.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use spotcast_core::queue::Stopping;
use spotcast_core::queue::{self, ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_core::scan::system_time_ns;
use spotcast_core::scanned;
use spotcast_core::text::{Section, document_sections};
use spotcast_core::{Database, JobKind};

use crate::image_text::{ReadError, SharedReader};
use crate::pdf::render::{self, RenderError};
use crate::pdf::{Child, LibrarySource};

const NO_LIBRARY: &str = "the PDF library is not installed; run `spotcast documents setup`";
const NO_CHILD: &str = "the PDF reader could not be found";
const CANNOT_READ: &str = "the PDF could not be read";

/// Runs scanned page jobs, one page per job.
pub struct ScannedPdfHandler {
    db: Arc<Database>,
    library: Arc<dyn LibrarySource>,
    reader: Arc<SharedReader>,
    child: Child,
    /// Longest time for one page. Tests make it short.
    timeout: Duration,
    stop: Stopping,
}

/// What a page's write found.
enum Written {
    /// The job no longer stands: it was removed or queued again. Nothing is written.
    Stale,
    /// The page is saved and more pages are left.
    More,
    /// The page is saved and it was the last one.
    Last,
}

impl ScannedPdfHandler {
    /// Makes the handler give up its slow work when `stop` is set.
    pub fn with_stop(mut self, stop: Stopping) -> Self {
        self.stop = stop;
        self
    }

    pub fn new(
        db: Arc<Database>,
        library: Arc<dyn LibrarySource>,
        reader: Arc<SharedReader>,
        child: Child,
    ) -> Self {
        Self::with_timeout(db, library, reader, child, render::TIMEOUT)
    }

    /// Like `new`, with another time limit for one page.
    pub fn with_timeout(
        db: Arc<Database>,
        library: Arc<dyn LibrarySource>,
        reader: Arc<SharedReader>,
        child: Child,
        timeout: Duration,
    ) -> Self {
        Self {
            db,
            library,
            reader,
            child,
            timeout,
            stop: Stopping::default(),
        }
    }

    fn process(&self, job: &ClaimedJob) -> Result<SaveFn, JobError> {
        let id = job.file.id;
        let key = self.reader.key().to_string();
        let path = Path::new(&job.file.path);
        let Some(library) = self.library.installed() else {
            return Err(JobError::Temporary(NO_LIBRARY.into()));
        };
        let Some(exe) = self.child.exe.clone() else {
            return Err(JobError::Temporary(NO_CHILD.into()));
        };
        // The file must still be the one the scanner saw. If it changed, the scanner queues it
        // again, so this job finishes without writing anything.
        if !unchanged(path, job)? {
            return Ok(nothing());
        }
        let next = {
            let conn = self
                .db
                .reader()
                .map_err(|_| temporary("the index could not be read"))?;
            scanned::next_page(&conn, id, &key)
                .map_err(|_| temporary("the index could not be read"))?
        };
        let Some(page) = next else {
            return Ok(finish(id));
        };
        let rendered =
            render::render_page_until(&exe, &library, path, page, self.timeout, &self.stop);
        let sections = match rendered {
            Ok(img) => self.read_page(&img, page)?,
            Err(RenderError::Temporary(message)) => return Err(JobError::Temporary(message)),
            Err(RenderError::Stopped) => return Err(JobError::Stopped),
            // A page that cannot be drawn has no text. It is still marked as read, so one bad
            // page does not stop the rest.
            Err(RenderError::Page) => Vec::new(),
        };
        let written = self.db.write(|tx| {
            if !queue::is_current(tx, job)? {
                return Ok(Written::Stale);
            }
            scanned::store_page(tx, id, page, &key, &sections)?;
            Ok(if scanned::next_page(tx, id, &key)?.is_some() {
                Written::More
            } else {
                Written::Last
            })
        });
        match written {
            Ok(Written::Stale) => Ok(nothing()),
            // The page is saved; the job goes back to the queue at once, and its attempt is
            // not counted.
            Ok(Written::More) => Err(JobError::Unfinished),
            Ok(Written::Last) => Ok(finish(id)),
            Err(_) => Err(temporary("the page could not be saved")),
        }
    }

    /// Reads one page. A reader that fails on it gives no text, as for a page that cannot be
    /// drawn. A reader that cannot be loaded is temporary.
    fn read_page(
        &self,
        img: &spotcast_models::RgbImage,
        page: u32,
    ) -> Result<Vec<Section>, JobError> {
        match self.reader.read(img) {
            Ok(text) => Ok(document_sections(Some(page), None, &text)),
            Err(ReadError::Load(message)) => Err(JobError::Temporary(message)),
            Err(ReadError::Failed) => Ok(Vec::new()),
        }
    }
}

impl JobHandler for ScannedPdfHandler {
    fn kind(&self) -> JobKind {
        JobKind::ScannedPdf
    }

    fn ready(&self) -> bool {
        self.library.installed().is_some() && self.reader.installed()
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<Result<SaveFn, JobError>> {
        jobs.iter().map(|job| self.process(job)).collect()
    }
}

/// True if the file is still a regular file with the size and modified time the job was
/// queued with. Nothing is read from it. A file that is gone is left to the scanner.
fn unchanged(path: &Path, job: &ClaimedJob) -> Result<bool, JobError> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io_error(&e)),
    };
    let mtime = meta.modified().map_or(0, system_time_ns);
    Ok(meta.is_file() && meta.len() == job.file.size && mtime == job.file.mtime_ns)
}

fn io_error(e: &io::Error) -> JobError {
    match e.kind() {
        io::ErrorKind::PermissionDenied => {
            JobError::Permanent("the file cannot be read: permission denied".into())
        }
        kind => JobError::Temporary(format!("{CANNOT_READ} ({kind:?})")),
    }
}

fn temporary(message: &str) -> JobError {
    JobError::Temporary(message.to_string())
}

fn nothing() -> SaveFn {
    Box::new(|_| Ok(()))
}

/// The save of the last page: the file is embedded again if its OCR text has no passages.
fn finish(id: i64) -> SaveFn {
    Box::new(move |tx| scanned::finish(tx, id))
}

#[cfg(all(test, unix))]
mod tests;
