//! Text read from pictures. The reader is a program that turns a picture into text; it
//! comes from a `TextReaderSource`, so tests can give a fake. The job is one picture at a
//! time. See "Text in pictures" in `docs/ENGINE.md`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use spotcast_core::image_text as core_image_text;
use spotcast_core::photos::MIN_SIDE;
use spotcast_core::queue::{ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_core::text::document_sections;
use spotcast_core::{Database, JobKind};
use spotcast_models::{
    Error as ModelError, ModelStore, OcrModel, OcrReader, RgbImage, decode_photo_bytes, read_photo,
};

use crate::photos::model_threads;

/// The reader is freed this long after the last picture, as the photo model is.
pub const UNLOAD_AFTER: Duration = Duration::from_secs(60);

const LOAD_FAILED: &str = "the text reader could not be loaded";
const READ_FAILED: &str = "the text reader could not read this picture";

/// Reads the text of one picture. Errors must not contain paths or the text read.
pub trait TextReader: Send {
    fn read(&mut self, img: &RgbImage) -> Result<String, String>;
}

/// Where the text reader comes from. Never downloads anything.
pub trait TextReaderSource: Send + Sync {
    /// Names the reader and its version. A new key reads the pictures again.
    fn key(&self) -> &str;
    /// True if the reader's files are on disk and verified.
    fn installed(&self) -> bool;
    fn load(&self) -> Result<Box<dyn TextReader>, String>;
}

/// The OCR model that reads text in pictures. Its files are installed by `spotcast ocr setup`.
const OCR_MODEL: OcrModel = OcrModel::PpOcrV6Small;

/// Where the OCR reader comes from: the model store, in the default location unless the
/// config names another folder. Never downloads anything.
pub struct OcrSource {
    store: Option<ModelStore>,
}

impl OcrSource {
    /// `models_dir` is the folder to look in. None means the default location.
    pub fn new(models_dir: Option<std::path::PathBuf>) -> Self {
        let store = match models_dir {
            Some(dir) => Some(ModelStore::at(dir)),
            None => ModelStore::default_location().ok(),
        };
        Self { store }
    }
}

impl TextReaderSource for OcrSource {
    fn key(&self) -> &str {
        "ppocrv6-small/v1"
    }

    fn installed(&self) -> bool {
        self.store
            .as_ref()
            .is_some_and(|s| s.installed_ocr(OCR_MODEL).is_some())
    }

    fn load(&self) -> Result<Box<dyn TextReader>, String> {
        let files = self
            .store
            .as_ref()
            .and_then(|s| s.installed_ocr(OCR_MODEL))
            .ok_or("the text reader is not installed")?;
        let reader =
            OcrReader::load(&files, model_threads()).map_err(|_| LOAD_FAILED.to_string())?;
        Ok(Box::new(Ocr { reader }))
    }
}

struct Ocr {
    reader: OcrReader,
}

impl TextReader for Ocr {
    fn read(&mut self, img: &RgbImage) -> Result<String, String> {
        self.reader.read(img).map_err(|_| READ_FAILED.to_string())
    }
}

/// The text reader, shared by every job that reads text by OCR: pictures and scanned PDF
/// pages. It is loaded for the first read that needs it, and freed after a time without
/// reads. One instance exists per engine, so two jobs never hold two copies.
pub struct SharedReader {
    source: Arc<dyn TextReaderSource>,
    unload_after: Duration,
    slot: Mutex<Slot>,
}

struct Slot {
    reader: Option<Box<dyn TextReader>>,
    last_used: Instant,
}

/// Why a read failed. `Load` means the reader could not start, which is not the picture's
/// fault. `Failed` means this read failed, or the reader panicked, and the next read loads
/// a fresh reader.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadError {
    Load(String),
    Failed,
}

impl SharedReader {
    pub fn new(source: Arc<dyn TextReaderSource>, unload_after: Duration) -> Self {
        Self {
            source,
            unload_after,
            slot: Mutex::new(Slot {
                reader: None,
                last_used: Instant::now(),
            }),
        }
    }

    /// The key of the reader, which names the text it reads.
    pub fn key(&self) -> &str {
        self.source.key()
    }

    /// True if the reader's files are on disk.
    pub fn installed(&self) -> bool {
        self.source.installed()
    }

    /// Reads the text of one picture or page. The lock is held for the read, so reads run
    /// one at a time.
    pub fn read(&self, img: &RgbImage) -> Result<String, ReadError> {
        let mut slot = lock(&self.slot);
        slot.last_used = Instant::now();
        if slot.reader.is_none() {
            let reader = self
                .source
                .load()
                .map_err(|_| ReadError::Load(LOAD_FAILED.to_string()))?;
            slot.reader = Some(reader);
        }
        let Some(reader) = slot.reader.as_mut() else {
            return Err(ReadError::Load(LOAD_FAILED.to_string()));
        };
        match catch_unwind(AssertUnwindSafe(|| reader.read(img))) {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(_)) => Err(ReadError::Failed),
            Err(_) => {
                // The reader is dropped, so the next read loads a fresh one.
                slot.reader = None;
                spotcast_platform::memory::trim_heap();
                Err(ReadError::Failed)
            }
        }
    }

    /// Frees the reader once it has not been used for `unload_after`, or at once when
    /// `paused` (the queue asks for memory to be freed). Returns how long until it should be
    /// asked again, or None if there is nothing to free.
    pub fn idle(&self, paused: bool) -> Option<Duration> {
        let mut slot = lock(&self.slot);
        slot.reader.as_ref()?;
        let idle_for = if paused {
            self.unload_after
        } else {
            slot.last_used.elapsed()
        };
        if idle_for >= self.unload_after {
            slot.reader = None;
            spotcast_platform::memory::trim_heap();
            return None;
        }
        Some(self.unload_after - idle_for)
    }
}

/// Runs image text jobs, one picture at a time, with the shared reader.
pub struct ImageTextHandler {
    db: Arc<Database>,
    reader: Arc<SharedReader>,
}

impl ImageTextHandler {
    pub fn new(db: Arc<Database>, reader: Arc<SharedReader>) -> Self {
        Self { db, reader }
    }

    fn process(&self, job: &ClaimedJob) -> Result<SaveFn, JobError> {
        let id = job.file.id;
        let key = self.reader.key().to_string();
        let path = Path::new(&job.file.path);
        let bytes = match read_photo(path) {
            Ok(bytes) => bytes,
            Err(e) => return read_failure(id, &e),
        };
        let hash = Sha256::digest(&bytes).to_vec();
        let done = {
            let conn = self
                .db
                .reader()
                .map_err(|_| temporary("the index could not be read"))?;
            core_image_text::is_done(&conn, id, &key, &hash)
                .map_err(|_| temporary("the index could not be read"))?
        };
        if done {
            return Ok(nothing());
        }
        let img = match decode_photo_bytes(&bytes, path) {
            Ok(img) => img,
            // Too large to decode safely: the old text does not fit the file any more.
            Err(ModelError::ImageTooLarge { .. }) => return Ok(clear_text(id)),
            Err(_) => return Ok(store_text(id, key, hash, Vec::new())),
        };
        drop(bytes);
        let (width, height) = img.dimensions();
        if width.max(height) < MIN_SIDE {
            // An icon has no text worth reading, but it still counts as done.
            return Ok(store_text(id, key, hash, Vec::new()));
        }
        let text = self.read_text(&img, id)?;
        let sections = document_sections(None, None, &text);
        Ok(store_text(id, key, hash, sections))
    }

    /// Runs the reader on a picture. A reader that fails for this picture makes the job
    /// permanently failed, and its old text is removed, since it no longer fits the file.
    fn read_text(&self, img: &RgbImage, id: i64) -> Result<String, JobError> {
        match self.reader.read(img) {
            Ok(text) => Ok(text),
            Err(ReadError::Load(message)) => Err(temporary(&message)),
            Err(ReadError::Failed) => {
                // Removed in its own write. If that fails, the old text stays, and the
                // failed job says why the picture has no new text.
                let _ = self.db.write(|tx| core_image_text::clear(tx, id));
                Err(permanent(READ_FAILED))
            }
        }
    }
}

impl JobHandler for ImageTextHandler {
    fn kind(&self) -> JobKind {
        JobKind::ImageText
    }

    fn ready(&self) -> bool {
        self.reader.installed()
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<Result<SaveFn, JobError>> {
        jobs.iter().map(|job| self.process(job)).collect()
    }

    fn idle(&self, idle_for: Duration) -> Option<Duration> {
        // The queue passes Duration::MAX while it is paused.
        self.reader.idle(idle_for == Duration::MAX)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn temporary(message: &str) -> JobError {
    JobError::Temporary(message.to_string())
}

fn permanent(message: &str) -> JobError {
    JobError::Permanent(message.to_string())
}

fn nothing() -> SaveFn {
    Box::new(|_| Ok(()))
}

/// Saves the text of a picture, with the hash it was read from, when the job still stands.
fn store_text(
    id: i64,
    key: String,
    hash: Vec<u8>,
    sections: Vec<spotcast_core::text::Section>,
) -> SaveFn {
    Box::new(move |tx| core_image_text::store(tx, id, &key, &hash, &sections))
}

/// Removes the text and the row of a picture, in the job's own transaction.
fn clear_text(id: i64) -> SaveFn {
    Box::new(move |tx| core_image_text::clear(tx, id))
}

/// A picture that cannot be read. The photo job reports a file that is too large or not
/// permitted, so this job finishes without an error for those. A file that is gone is left
/// to the scanner. A file that cannot be read keeps its text, since it is not known to have
/// changed, but loses its row, so the next start or change reads it again.
fn read_failure(id: i64, e: &ModelError) -> Result<SaveFn, JobError> {
    match e {
        ModelError::Io { source, .. } => match source.kind() {
            std::io::ErrorKind::NotFound => Ok(nothing()),
            std::io::ErrorKind::PermissionDenied => {
                Ok(Box::new(move |tx| core_image_text::forget_row(tx, id)))
            }
            kind => Err(temporary(&format!("the file could not be read ({kind:?})"))),
        },
        // Too large, or no longer a picture: the old text does not belong to the file.
        ModelError::ImageTooLarge { .. } | ModelError::Image { .. } => Ok(clear_text(id)),
        _ => Err(permanent("the file cannot be read")),
    }
}
