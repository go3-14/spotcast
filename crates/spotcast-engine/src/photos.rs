//! Photo jobs: reading, hashing, decoding and embedding pictures. The model is loaded
//! on demand and freed when the queue has been idle. See "Photos" in `docs/ENGINE.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};
use spotcast_core::photos::{self, PhotoData};
use spotcast_core::queue::Stopping;
use spotcast_core::queue::{ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_core::vectors::Quantized;
use spotcast_core::{Database, JobKind};
use spotcast_models::{
    Error as ModelError, ImageEncoder, ModelStore, PhotoModel, Precision, RgbImage,
    decode_photo_bytes, make_thumbnail, preferred_batch_size, preprocess_image, read_photo,
};

/// The key of the photo model in the database. A new model gets a new key, so its
/// vectors are queued again.
pub const MODEL_KEY: &str = "siglip2-b16-224/full";
const PHOTO_MODEL: PhotoModel = PhotoModel::Siglip2B16;
const PRECISION: Precision = Precision::Full;
/// Thumbnails have their longer side at most this long.
const THUMBNAIL_SIDE: u32 = 256;
const MAX_BATCH: usize = 4;
/// Threads that read, hash, decode and preprocess pictures.
const READ_THREADS: usize = 2;
/// The model runs on a quarter of the CPU threads, at most this many.
const MAX_MODEL_THREADS: usize = 4;
/// The model is freed this long after the last photo job, unless asked sooner.
pub const UNLOAD_AFTER: Duration = Duration::from_secs(60);

const LOAD_FAILED: &str = "the photo model could not be loaded";

/// A model that turns preprocessed pictures into vectors.
pub trait ImageModel: Send {
    /// One vector per input, in order. Errors must not contain paths or file contents.
    fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String>;
}

/// Where the photo model comes from. Tests use a fake.
pub trait ImageModelSource: Send + Sync {
    /// True if the model's files are on disk and verified. Never downloads.
    fn installed(&self) -> bool;
    fn load(&self) -> Result<Box<dyn ImageModel>, String>;
}

/// Threads for inference: a quarter of the CPUs, from 1 to 4.
pub fn model_threads() -> usize {
    let cpus = thread::available_parallelism().map_or(1, |n| n.get());
    (cpus / 4).clamp(1, MAX_MODEL_THREADS)
}

/// The SigLIP2 model in the models folder.
pub struct SiglipSource {
    store: Option<ModelStore>,
}

impl SiglipSource {
    /// `models_dir` is the folder to look in. None means the default location.
    pub fn new(models_dir: Option<PathBuf>) -> Self {
        let store = match models_dir {
            Some(dir) => Some(ModelStore::at(dir)),
            None => ModelStore::default_location().ok(),
        };
        Self { store }
    }
}

impl ImageModelSource for SiglipSource {
    fn installed(&self) -> bool {
        self.store
            .as_ref()
            .is_some_and(|s| s.installed_image(PHOTO_MODEL, PRECISION).is_some())
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        let files = self
            .store
            .as_ref()
            .and_then(|s| s.installed_image(PHOTO_MODEL, PRECISION))
            .ok_or("the photo model is not installed")?;
        let encoder =
            ImageEncoder::load(&files, model_threads()).map_err(|_| LOAD_FAILED.to_string())?;
        Ok(Box::new(Siglip { encoder }))
    }
}

struct Siglip {
    encoder: ImageEncoder,
}

impl ImageModel for Siglip {
    fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String> {
        let vectors = self
            .encoder
            .embed_preprocessed(inputs)
            .map_err(|_| "the photo model failed".to_string())?;
        Ok(vectors.iter().map(|v| v.as_slice().to_vec()).collect())
    }
}

/// What reading one picture found.
enum Outcome {
    /// The file is gone. The scanner removes its entry.
    Gone,
    /// Same contents, and the vector for this model is stored.
    Done,
    Failed(JobError),
    Picture(Picture),
}

/// A decoded picture, reduced to what is stored. `input` is None for an icon.
struct Picture {
    hash: Vec<u8>,
    width: u32,
    height: u32,
    thumbnail: Option<Vec<u8>>,
    input: Option<Vec<f32>>,
}

/// Runs photo jobs. The model is loaded for the first photo that needs it.
pub struct PhotoHandler {
    db: Arc<Database>,
    source: Arc<dyn ImageModelSource>,
    unload_after: Duration,
    model: Mutex<Option<Box<dyn ImageModel>>>,
    stop: Stopping,
}

impl PhotoHandler {
    /// Makes the handler give up its slow work when `stop` is set.
    pub fn with_stop(mut self, stop: Stopping) -> Self {
        self.stop = stop;
        self
    }

    pub fn new(
        db: Arc<Database>,
        source: Arc<dyn ImageModelSource>,
        unload_after: Duration,
    ) -> Self {
        Self {
            db,
            source,
            unload_after,
            model: Mutex::new(None),
            stop: Stopping::default(),
        }
    }

    pub fn model_loaded(&self) -> bool {
        lock(&self.model).is_some()
    }

    /// Reads and decodes the pictures of a batch, on two threads.
    fn read_all(&self, jobs: &[ClaimedJob]) -> Vec<Outcome> {
        let per_thread = jobs.len().div_ceil(READ_THREADS).max(1);
        let db = self.db.as_ref();
        thread::scope(|scope| {
            let handles: Vec<_> = jobs
                .chunks(per_thread)
                .map(|chunk| {
                    let handle = scope.spawn(move || read_chunk(db, chunk));
                    (chunk.len(), handle)
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|(len, handle)| {
                    handle.join().unwrap_or_else(|_| {
                        (0..len)
                            .map(|_| Outcome::Failed(temporary("the picture could not be read")))
                            .collect()
                    })
                })
                .collect()
        })
    }

    /// Embeds the pictures that need a vector and turns every outcome into its save.
    fn finish(
        &self,
        jobs: &[ClaimedJob],
        mut outcomes: Vec<Outcome>,
    ) -> Vec<Result<SaveFn, JobError>> {
        let mut inputs = Vec::new();
        for (index, outcome) in outcomes.iter_mut().enumerate() {
            if let Outcome::Picture(picture) = outcome
                && let Some(input) = picture.input.take()
            {
                inputs.push((index, input));
            }
        }
        let mut vectors = self.embed_pending(inputs);
        jobs.iter()
            .zip(outcomes)
            .enumerate()
            .map(|(index, (job, outcome))| finish_one(job.file.id, outcome, vectors.remove(&index)))
            .collect()
    }

    /// Embeds in groups of the model's preferred size. A group that fails is tried one
    /// picture at a time, so that one bad picture does not fail the others.
    fn embed_pending(
        &self,
        inputs: Vec<(usize, Vec<f32>)>,
    ) -> HashMap<usize, Result<Vec<f32>, JobError>> {
        let mut out = HashMap::new();
        if inputs.is_empty() {
            return out;
        }
        let mut slot = lock(&self.model);
        if slot.is_none() {
            match self.source.load() {
                Ok(model) => *slot = Some(model),
                Err(_) => return fail_all(&inputs, temporary(LOAD_FAILED)),
            }
        }
        let Some(model) = slot.as_mut() else {
            return fail_all(&inputs, temporary(LOAD_FAILED));
        };
        for group in inputs.chunks(preferred_batch_size(PHOTO_MODEL)) {
            if self.stop.is_set() {
                for (index, _) in group {
                    out.insert(*index, Err(JobError::Stopped));
                }
                continue;
            }
            let pictures: Vec<Vec<f32>> = group.iter().map(|(_, v)| v.clone()).collect();
            match model.embed(&pictures) {
                Ok(vectors) if vectors.len() == group.len() => {
                    for ((index, _), vector) in group.iter().zip(vectors) {
                        out.insert(*index, Ok(vector));
                    }
                }
                _ => {
                    for (index, input) in group {
                        out.insert(*index, embed_alone(model.as_mut(), input));
                    }
                }
            }
        }
        out
    }
}

impl JobHandler for PhotoHandler {
    fn kind(&self) -> JobKind {
        JobKind::Image
    }

    fn max_batch(&self) -> usize {
        MAX_BATCH
    }

    fn ready(&self) -> bool {
        self.source.installed()
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<Result<SaveFn, JobError>> {
        let outcomes = self.read_all(jobs);
        self.finish(jobs, outcomes)
    }

    fn idle(&self, idle_for: Duration) -> Option<Duration> {
        let mut slot = lock(&self.model);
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

fn fail_all(
    inputs: &[(usize, Vec<f32>)],
    error: JobError,
) -> HashMap<usize, Result<Vec<f32>, JobError>> {
    inputs
        .iter()
        .map(|(index, _)| (*index, Err(error.clone())))
        .collect()
}

/// Embeds one picture on its own. A failure makes that picture permanently failed.
fn embed_alone(model: &mut dyn ImageModel, input: &[f32]) -> Result<Vec<f32>, JobError> {
    match model.embed(&[input.to_vec()]) {
        Ok(mut vectors) if vectors.len() == 1 => Ok(vectors.swap_remove(0)),
        _ => Err(permanent("the photo model could not read this picture")),
    }
}

/// Reads one chunk of a batch with its own reader connection.
fn read_chunk(db: &Database, chunk: &[ClaimedJob]) -> Vec<Outcome> {
    let Ok(conn) = db.reader() else {
        return chunk
            .iter()
            .map(|_| Outcome::Failed(temporary("the index could not be read")))
            .collect();
    };
    chunk.iter().map(|job| read_one(db, &conn, job)).collect()
}

fn read_one(db: &Database, conn: &rusqlite::Connection, job: &ClaimedJob) -> Outcome {
    let id = job.file.id;
    let path = Path::new(&job.file.path);
    let bytes = match read_photo(path) {
        Ok(bytes) => bytes,
        // A file that is no longer a picture, or is too large, loses its old data.
        Err(ModelError::Image { .. } | ModelError::ImageTooLarge { .. }) => {
            let _ = db.write(|tx| photos::clear(tx, id));
            return Outcome::Failed(permanent("the file cannot be read"));
        }
        Err(e) => return read_failure(&e),
    };
    let hash = Sha256::digest(&bytes).to_vec();
    match photos::is_done(conn, id, MODEL_KEY, &hash) {
        Ok(true) => return Outcome::Done,
        Ok(false) => {}
        Err(_) => return Outcome::Failed(temporary("the index could not be read")),
    }
    let decoded = match decode_photo_bytes(&bytes, path) {
        Ok(decoded) => decoded,
        Err(_) => return undecodable(db, id),
    };
    drop(bytes);
    let outcome = match make_picture(&decoded.image, decoded.width, decoded.height, hash) {
        Ok(picture) => Outcome::Picture(picture),
        Err(_) => return undecodable(db, id),
    };
    drop(decoded);
    outcome
}

/// The thumbnail and model input of a picture. Icons get neither.
/// `width` and `height` are the size of the original picture, which is what is stored. The
/// pixels may be a half-size copy of a very large picture.
fn make_picture(
    img: &RgbImage,
    width: u32,
    height: u32,
    hash: Vec<u8>,
) -> spotcast_models::Result<Picture> {
    let icon = width.max(height) < photos::MIN_SIDE;
    let thumbnail = if icon {
        None
    } else {
        Some(make_thumbnail(img, THUMBNAIL_SIDE)?)
    };
    let input = if icon {
        None
    } else {
        Some(preprocess_image(PHOTO_MODEL, img)?)
    };
    Ok(Picture {
        hash,
        width,
        height,
        thumbnail,
        input,
    })
}

fn read_failure(e: &ModelError) -> Outcome {
    match e {
        ModelError::Io { source, .. } => match source.kind() {
            std::io::ErrorKind::NotFound => Outcome::Gone,
            std::io::ErrorKind::PermissionDenied => {
                Outcome::Failed(permanent("the file cannot be read: permission denied"))
            }
            kind => Outcome::Failed(temporary(&format!("the file could not be read ({kind:?})"))),
        },
        ModelError::ImageTooLarge { .. } => {
            Outcome::Failed(permanent("the file is too large to decode safely"))
        }
        _ => Outcome::Failed(permanent("the file cannot be read")),
    }
}

/// A picture that cannot be decoded loses its old data, in its own write. The job fails
/// for good until the file changes.
fn undecodable(db: &Database, id: i64) -> Outcome {
    // If this write fails, the old data stays, and the failed job says what happened.
    let _ = db.write(|tx| photos::clear(tx, id));
    Outcome::Failed(permanent("the picture cannot be decoded"))
}

fn finish_one(
    id: i64,
    outcome: Outcome,
    vector: Option<Result<Vec<f32>, JobError>>,
) -> Result<SaveFn, JobError> {
    match outcome {
        Outcome::Gone | Outcome::Done => Ok(Box::new(|_| Ok(()))),
        Outcome::Failed(error) => Err(error),
        Outcome::Picture(picture) => {
            let quantized = match vector {
                None => None,
                Some(Err(error)) => return Err(error),
                Some(Ok(raw)) => Some(
                    Quantized::from_unit(&raw)
                        .ok_or_else(|| permanent("the photo model gave no usable vector"))?,
                ),
            };
            Ok(save_photo(id, picture, quantized))
        }
    }
}

fn save_photo(id: i64, picture: Picture, vector: Option<Quantized>) -> SaveFn {
    let data = PhotoData {
        width: picture.width,
        height: picture.height,
        hash: picture.hash,
        thumbnail: picture.thumbnail,
        vector,
    };
    Box::new(move |tx| photos::save(tx, id, MODEL_KEY, &data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use spotcast_core::queue::{Queue, Step};
    use spotcast_core::{PowerSource, SystemClock, jobs};
    use spotcast_models::image::{Rgb, RgbImage};

    struct NoBattery;

    impl PowerSource for NoBattery {
        fn on_battery(&self) -> bool {
            false
        }
    }

    /// Counts loads and embedded pictures. Batches of more than one picture fail when
    /// `refuse_batches` is set, so that the one-by-one fallback runs.
    #[derive(Default)]
    struct Fake {
        installed: AtomicBool,
        fail_load: AtomicBool,
        refuse_batches: AtomicBool,
        loads: AtomicUsize,
        embedded: Arc<AtomicUsize>,
    }

    impl Fake {
        fn new() -> Arc<Self> {
            let fake = Self::default();
            fake.installed.store(true, Ordering::SeqCst);
            Arc::new(fake)
        }
    }

    struct FakeModel {
        embedded: Arc<AtomicUsize>,
        refuse_batches: bool,
    }

    impl ImageModel for FakeModel {
        fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String> {
            if self.refuse_batches && inputs.len() > 1 {
                return Err("refused".to_string());
            }
            self.embedded.fetch_add(inputs.len(), Ordering::SeqCst);
            Ok(inputs.iter().map(|i| vec![1.0, i[0] + 2.0, 0.5]).collect())
        }
    }

    impl ImageModelSource for Fake {
        fn installed(&self) -> bool {
            self.installed.load(Ordering::SeqCst)
        }

        fn load(&self) -> Result<Box<dyn ImageModel>, String> {
            self.loads.fetch_add(1, Ordering::SeqCst);
            if self.fail_load.load(Ordering::SeqCst) {
                return Err("broken".to_string());
            }
            Ok(Box::new(FakeModel {
                embedded: self.embedded.clone(),
                refuse_batches: self.refuse_batches.load(Ordering::SeqCst),
            }))
        }
    }

    struct Harness {
        dir: tempfile::TempDir,
        db: Arc<Database>,
        next: usize,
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
            Self { dir, db, next: 0 }
        }

        /// Writes a picture of the given size and queues it. Returns its file id.
        fn picture(&mut self, width: u32, height: u32) -> i64 {
            self.next += 1;
            let name = format!("p{}.png", self.next);
            let path = self.dir.path().join(&name);
            RgbImage::from_fn(width, height, |x, y| Rgb([x as u8, y as u8, 7]))
                .save(&path)
                .unwrap();
            self.file_at(&path, &name)
        }

        fn file_at(&self, path: &Path, name: &str) -> i64 {
            self.db
                .write(|tx| {
                    tx.execute(
                        "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                         VALUES (1, ?1, ?2, 'image', 1, 1)",
                        (path.display().to_string(), name),
                    )?;
                    let id = tx.last_insert_rowid();
                    jobs::enqueue(tx, id, JobKind::Image, photos::JOB_PRIORITY)?;
                    Ok(id)
                })
                .unwrap()
        }

        fn queue(&self, handler: Arc<PhotoHandler>) -> Queue {
            Queue::new(
                self.db.clone(),
                vec![handler as Arc<dyn JobHandler>],
                Arc::new(NoBattery),
                Arc::new(SystemClock),
            )
            .unwrap()
        }

        fn count(&self, sql: &str) -> i64 {
            self.db
                .reader()
                .unwrap()
                .query_row(sql, [], |r| r.get(0))
                .unwrap()
        }

        fn ran(&self, queue: &Queue) -> usize {
            match queue.run_once().unwrap() {
                Step::Ran { jobs, .. } => jobs,
                other => panic!("expected a batch, got {other:?}"),
            }
        }
    }

    fn handler(db: &Arc<Database>, fake: &Arc<Fake>, unload_after: Duration) -> Arc<PhotoHandler> {
        Arc::new(PhotoHandler::new(db.clone(), fake.clone(), unload_after))
    }

    #[test]
    fn the_model_loads_once_for_many_photos_and_is_freed_when_idle() {
        let mut h = Harness::new();
        let fake = Fake::new();
        let photo = handler(&h.db, &fake, Duration::from_millis(50));
        let queue = h.queue(photo.clone());
        for _ in 0..3 {
            h.picture(200, 150);
        }
        assert_eq!(h.ran(&queue), 3);
        assert_eq!(fake.loads.load(Ordering::SeqCst), 1);
        assert_eq!(fake.embedded.load(Ordering::SeqCst), 3);
        assert!(photo.model_loaded());

        // Asked again soon after the last photo: still loaded, and asked again later.
        assert_eq!(
            photo.idle(Duration::from_millis(10)),
            Some(Duration::from_millis(40))
        );
        assert!(photo.model_loaded());
        assert_eq!(photo.idle(Duration::from_millis(60)), None);
        assert!(!photo.model_loaded());

        h.picture(200, 150);
        assert_eq!(h.ran(&queue), 1);
        assert_eq!(
            fake.loads.load(Ordering::SeqCst),
            2,
            "loaded again for the next photo"
        );
    }

    #[test]
    fn a_paused_queue_frees_the_model_at_once() {
        let mut h = Harness::new();
        let fake = Fake::new();
        let photo = handler(&h.db, &fake, UNLOAD_AFTER);
        let queue = h.queue(photo.clone());
        h.picture(200, 150);
        h.ran(&queue);
        assert!(photo.model_loaded());
        assert_eq!(photo.idle(Duration::MAX), None);
        assert!(!photo.model_loaded());
    }

    #[test]
    fn a_touched_photo_is_not_processed_again_and_loads_nothing() {
        let mut h = Harness::new();
        let first = Fake::new();
        let photo = handler(&h.db, &first, UNLOAD_AFTER);
        let queue = h.queue(photo);
        let id = h.picture(200, 150);
        h.ran(&queue);
        assert_eq!(first.embedded.load(Ordering::SeqCst), 1);

        // Queued again with the same contents, to a model that must not be needed.
        let second = Fake::new();
        let photo = handler(&h.db, &second, UNLOAD_AFTER);
        let queue = h.queue(photo);
        h.db.write(|tx| jobs::enqueue(tx, id, JobKind::Image, photos::JOB_PRIORITY))
            .unwrap();
        assert_eq!(h.ran(&queue), 1);
        assert_eq!(second.loads.load(Ordering::SeqCst), 0);
        assert_eq!(second.embedded.load(Ordering::SeqCst), 0);
        assert_eq!(h.count("SELECT count(*) FROM jobs"), 0);
    }

    #[test]
    fn icons_get_size_only_and_no_model() {
        let mut h = Harness::new();
        let fake = Fake::new();
        let photo = handler(&h.db, &fake, UNLOAD_AFTER);
        let queue = h.queue(photo);
        h.picture(64, 64);
        assert_eq!(h.ran(&queue), 1);
        assert_eq!(fake.loads.load(Ordering::SeqCst), 0);
        assert_eq!(h.count("SELECT count(*) FROM images"), 1);
        assert_eq!(h.count("SELECT count(*) FROM image_vectors"), 0);
        assert_eq!(h.count("SELECT count(*) FROM thumbnails"), 0);
    }

    /// A picture is replaced by a named pipe after it was indexed, before its job runs. The
    /// job must end without waiting for a writer, its old data must go, and the next picture
    /// must still be read.
    #[cfg(unix)]
    #[test]
    fn a_pipe_that_replaced_a_picture_ends_its_job_and_the_next_is_read() {
        let mut h = Harness::new();
        let fake = Fake::new();
        let photo = handler(&h.db, &fake, UNLOAD_AFTER);
        let queue = h.queue(photo);
        let old = h.picture(200, 150);
        assert_eq!(h.ran(&queue), 1);
        assert_eq!(h.count("SELECT count(*) FROM image_vectors"), 1);
        let path = h.dir.path().join("p1.png");
        std::fs::remove_file(&path).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        h.db.write(|tx| jobs::enqueue(tx, old, JobKind::Image, photos::JOB_PRIORITY))
            .unwrap();
        let next = h.picture(200, 150);
        let (tx, rx) = std::sync::mpsc::channel();
        let db = h.db.clone();
        std::thread::spawn(move || {
            let queue = Queue::new(
                db.clone(),
                vec![handler(&db, &fake, UNLOAD_AFTER) as Arc<dyn JobHandler>],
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
                "SELECT count(*) FROM image_vectors WHERE file_id = {old}"
            )),
            0
        );
        assert_eq!(
            h.count(&format!(
                "SELECT count(*) FROM image_vectors WHERE file_id = {next}"
            )),
            1
        );
        // The old picture's job failed for good (its file is no longer a picture), and the
        // next picture's job is done.
        assert_eq!(
            h.count(&format!(
                "SELECT count(*) FROM jobs WHERE file_id = {old} AND state = 'failed'"
            )),
            1
        );
        assert_eq!(
            h.count(&format!("SELECT count(*) FROM jobs WHERE file_id = {next}")),
            0
        );
    }

    #[test]
    fn a_refused_group_is_tried_one_picture_at_a_time() {
        let mut h = Harness::new();
        let fake = Fake::new();
        fake.refuse_batches.store(true, Ordering::SeqCst);
        let photo = handler(&h.db, &fake, UNLOAD_AFTER);
        let queue = h.queue(photo);
        for _ in 0..3 {
            h.picture(200, 150);
        }
        assert_eq!(h.ran(&queue), 3);
        assert_eq!(h.count("SELECT count(*) FROM image_vectors"), 3);
        assert_eq!(h.count("SELECT count(*) FROM jobs"), 0);
    }

    #[test]
    fn a_model_that_cannot_load_makes_every_photo_retry() {
        let mut h = Harness::new();
        let fake = Fake::new();
        fake.fail_load.store(true, Ordering::SeqCst);
        let photo = handler(&h.db, &fake, UNLOAD_AFTER);
        let queue = h.queue(photo);
        h.picture(200, 150);
        h.picture(200, 150);
        assert_eq!(h.ran(&queue), 2);
        let (state, error): (String, String) =
            h.db.reader()
                .unwrap()
                .query_row("SELECT state, last_error FROM jobs LIMIT 1", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
        assert_eq!(state, "queued");
        assert_eq!(error, LOAD_FAILED);
    }

    #[test]
    fn a_broken_picture_fails_for_good_and_loses_its_old_data() {
        let mut h = Harness::new();
        let fake = Fake::new();
        let photo = handler(&h.db, &fake, UNLOAD_AFTER);
        let queue = h.queue(photo);
        let id = h.picture(200, 150);
        h.ran(&queue);
        assert_eq!(h.count("SELECT count(*) FROM image_vectors"), 1);

        let path = h.dir.path().join("p1.png");
        std::fs::write(&path, b"not a picture at all").unwrap();
        h.db.write(|tx| jobs::enqueue(tx, id, JobKind::Image, photos::JOB_PRIORITY))
            .unwrap();
        assert_eq!(h.ran(&queue), 1);
        assert_eq!(h.count("SELECT count(*) FROM image_vectors"), 0);
        let (state, error): (String, String) =
            h.db.reader()
                .unwrap()
                .query_row("SELECT state, last_error FROM jobs", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
        assert_eq!(state, "failed");
        assert!(!error.contains("p1.png"), "errors never name the file");
    }

    #[test]
    fn a_file_that_is_gone_is_finished_with_nothing_to_save() {
        let h = Harness::new();
        let fake = Fake::new();
        let photo = handler(&h.db, &fake, UNLOAD_AFTER);
        let queue = h.queue(photo);
        h.file_at(&h.dir.path().join("missing.png"), "missing.png");
        assert_eq!(h.ran(&queue), 1);
        assert_eq!(h.count("SELECT count(*) FROM jobs"), 0);
        assert_eq!(h.count("SELECT count(*) FROM images"), 0);
    }

    #[test]
    fn a_handler_with_no_model_installed_is_not_ready() {
        let h = Harness::new();
        let fake = Fake::new();
        fake.installed.store(false, Ordering::SeqCst);
        let photo = handler(&h.db, &fake, UNLOAD_AFTER);
        assert!(!photo.ready());
        assert!(!photo.model_loaded());
    }

    #[test]
    fn the_model_threads_are_a_quarter_of_the_cpus_at_most_four() {
        let threads = model_threads();
        assert!((1..=MAX_MODEL_THREADS).contains(&threads));
    }
}
