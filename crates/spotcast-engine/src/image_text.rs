//! Text read from pictures. The reader is a program that turns a picture into text; it
//! comes from a `TextReaderSource`, so tests can give a fake. The job is one picture at a
//! time. See "Text in pictures" in `docs/ENGINE.md`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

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

/// Runs image text jobs. The reader is loaded for the first picture that needs it.
pub struct ImageTextHandler {
    db: Arc<Database>,
    source: Arc<dyn TextReaderSource>,
    unload_after: Duration,
    reader: Mutex<Option<Box<dyn TextReader>>>,
}

impl ImageTextHandler {
    pub fn new(
        db: Arc<Database>,
        source: Arc<dyn TextReaderSource>,
        unload_after: Duration,
    ) -> Self {
        Self {
            db,
            source,
            unload_after,
            reader: Mutex::new(None),
        }
    }

    fn process(&self, job: &ClaimedJob) -> Result<SaveFn, JobError> {
        let id = job.file.id;
        let key = self.source.key().to_string();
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
        let mut slot = lock(&self.reader);
        if slot.is_none() {
            match self.source.load() {
                Ok(reader) => *slot = Some(reader),
                Err(_) => return Err(temporary(LOAD_FAILED)),
            }
        }
        let Some(reader) = slot.as_mut() else {
            return Err(temporary(LOAD_FAILED));
        };
        match catch_unwind(AssertUnwindSafe(|| reader.read(img))) {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(_)) => {
                drop(slot);
                self.forget_text(id);
                Err(permanent(READ_FAILED))
            }
            Err(_) => {
                // The reader is dropped, so the next picture loads a fresh one.
                *slot = None;
                spotcast_platform::memory::trim_heap();
                drop(slot);
                self.forget_text(id);
                Err(permanent(READ_FAILED))
            }
        }
    }

    /// Removes the old text of a picture in its own write. If that fails, the old text
    /// stays, and the failed job says why the picture has no new text.
    fn forget_text(&self, id: i64) {
        let _ = self.db.write(|tx| core_image_text::clear(tx, id));
    }
}

impl JobHandler for ImageTextHandler {
    fn kind(&self) -> JobKind {
        JobKind::ImageText
    }

    fn ready(&self) -> bool {
        self.source.installed()
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<Result<SaveFn, JobError>> {
        jobs.iter().map(|job| self.process(job)).collect()
    }

    fn idle(&self, idle_for: Duration) -> Option<Duration> {
        let mut slot = lock(&self.reader);
        slot.as_ref()?;
        if idle_for >= self.unload_after {
            drop(slot.take());
            spotcast_platform::memory::trim_heap();
            return None;
        }
        Some(self.unload_after - idle_for)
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
        ModelError::ImageTooLarge { .. } => Ok(clear_text(id)),
        _ => Err(permanent("the file cannot be read")),
    }
}
