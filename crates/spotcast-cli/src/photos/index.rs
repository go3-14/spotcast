//! `spotcast photos index`: walks a folder and embeds the photos that are new or
//! changed.
//!
//! Three kinds of thread take part. A walker thread lists the folder and sends the
//! photos that need work. Up to four workers decode and preprocess them, keeping
//! only the small model input. The main thread embeds them in batches and saves
//! each batch in one transaction.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use spotcast_models::{
    Embedding, ImageEncoder, PhotoModel, Precision, RgbImage, decode_photo, preferred_batch_size,
};

use super::store::{FileState, Store, Upsert};
use super::{
    ModelArgs, download_progress, escape_control, index_path, model_store, resolve_threads,
    warn_about_photo_precision,
};

/// Photos saved in one transaction. Inference batches are sized per model, see
/// `preferred_batch_size`.
pub const BATCH_SIZE: usize = 16;
/// Most threads that decode pictures, whatever `--threads` says.
const MAX_WORKERS: usize = 4;
/// Skipped photos listed at the end of a run.
const REPORT_LIMIT: usize = 20;
const EXTENSIONS: [&str; 6] = ["jpg", "jpeg", "png", "webp", "gif", "bmp"];

/// Turns preprocessed pictures into vectors. The real one is `ImageEncoder`; tests
/// use a fake.
pub trait PhotoEncoder {
    /// One vector per input, in order. Each input is one preprocessed picture.
    fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Embedding>>;
    /// The length of every vector.
    fn dim(&self) -> usize;
}

impl PhotoEncoder for ImageEncoder {
    fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Embedding>> {
        Ok(self.embed_preprocessed(inputs)?)
    }

    fn dim(&self) -> usize {
        ImageEncoder::dim(self)
    }
}

/// A photo that could not be indexed, and why.
#[derive(Debug, Clone)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct Summary {
    pub new: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub removed: u64,
    pub skipped: Vec<Skipped>,
    /// Problems reading the folder. While there are any, nothing is removed.
    pub walk_errors: Vec<String>,
    pub elapsed: Duration,
    /// Entries kept because the folder looked empty (possibly an unmounted drive).
    pub kept: u64,
}

pub struct Options {
    pub threads: usize,
    pub model: PhotoModel,
    pub photo_precision: Precision,
    /// Remove entries even when the folder looks empty.
    pub prune: bool,
}

/// A photo the walker found and that needs embedding.
struct Job {
    key: String,
    path: PathBuf,
    state: FileState,
    /// Whether the index already has an entry for it, now out of date.
    existed: bool,
}

enum Prepared {
    Ready(Job, Vec<f32>),
    Failed(Job, String),
}

#[derive(Default)]
struct WalkReport {
    /// Every candidate photo seen, by path.
    seen: HashSet<String>,
    errors: Vec<String>,
    unchanged: u64,
    skipped: Vec<Skipped>,
}

/// Brings the index in line with the folder `root`, which must be canonical.
pub fn index_folder<E, L, P>(
    store: &mut Store,
    root: &Path,
    opts: &Options,
    preprocess: P,
    load_encoder: L,
) -> Result<Summary>
where
    E: PhotoEncoder,
    L: FnOnce() -> Result<E>,
    P: Fn(&RgbImage) -> spotcast_models::Result<Vec<f32>> + Sync,
{
    let started = Instant::now();
    let existing = store.entries()?;
    let workers = opts.threads.clamp(1, MAX_WORKERS);
    let (job_tx, job_rx) = mpsc::sync_channel::<Job>(BATCH_SIZE * 2);
    let job_rx = Mutex::new(job_rx);
    let (done_tx, done_rx) = mpsc::sync_channel::<Prepared>(BATCH_SIZE * 2);

    let (walk, pipeline) = std::thread::scope(|scope| {
        let existing = &existing;
        let walker = scope.spawn(move || walk(root, existing, &job_tx));
        for _ in 0..workers {
            let done = done_tx.clone();
            let (jobs, preprocess) = (&job_rx, &preprocess);
            scope.spawn(move || worker(jobs, done, preprocess));
        }
        drop(done_tx);

        let mut writer = Writer {
            store: &mut *store,
            opts,
            load: Some(load_encoder),
            encoder: None,
            jobs: Vec::new(),
            inputs: Vec::new(),
            deletes: Vec::new(),
            summary: Summary::default(),
            reporter: Reporter::default(),
        };
        let result = writer.consume(done_rx);
        if result.is_err() {
            // Keep the walker from blocking on a full queue nobody reads any more.
            let rx = job_rx.lock().unwrap_or_else(|e| e.into_inner());
            for _ in rx.iter() {}
        }
        let summary = result.map(|()| writer.summary);
        let walk = walker.join().expect("the folder walker panicked");
        (walk, summary)
    });

    let mut summary = pipeline?;
    let looks_empty = walk.seen.is_empty() && walk.skipped.is_empty();
    summary.unchanged = walk.unchanged;
    summary.skipped.extend(walk.skipped);
    summary.walk_errors = walk.errors;
    if summary.walk_errors.is_empty() {
        // Only an entry under `root` whose file was not seen is gone. Path components
        // are compared, so a sibling such as `<root>2` is never touched.
        let stale: Vec<&str> = existing
            .keys()
            .filter(|k| Path::new(k).starts_with(root) && !walk.seen.contains(k.as_str()))
            .map(String::as_str)
            .collect();
        // A folder with no photos at all while the index has many is most likely an
        // unmounted drive. Keep the entries unless the user asks to prune.
        if !stale.is_empty() && looks_empty && !opts.prune {
            summary.kept = stale.len() as u64;
        } else if !stale.is_empty() {
            store.save(&[], &stale)?;
            summary.removed += stale.len() as u64;
        }
    }
    summary.elapsed = started.elapsed();
    Ok(summary)
}

/// Lists the folder. Sends each candidate that is new or changed to `jobs`.
fn walk(
    root: &Path,
    existing: &HashMap<String, FileState>,
    jobs: &mpsc::SyncSender<Job>,
) -> WalkReport {
    let mut report = WalkReport::default();
    // `parents(false)`: ignore files above the folder, such as a repository ignoring
    // its own data folder, must not hide the photos the user pointed at.
    let walker = ignore::WalkBuilder::new(root)
        .require_git(false)
        .parents(false)
        .follow_links(false)
        .build();
    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                report.errors.push(e.to_string());
                continue;
            }
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        if !is_candidate(path) {
            continue;
        }
        let Some(key) = path.to_str() else {
            report.skipped.push(Skipped {
                path: path.to_string_lossy().into_owned(),
                reason: "the file name is not valid UTF-8".to_string(),
            });
            continue;
        };
        report.seen.insert(key.to_string());

        // Read size and time before any decoding, so a file that changes while it is
        // being indexed is picked up by the next run.
        let state = match entry
            .metadata()
            .map_err(|e| e.to_string())
            .and_then(|m| file_state(&m))
        {
            Ok(state) => state,
            Err(e) => {
                report
                    .errors
                    .push(format!("cannot read {}: {e}", escape_control(key)));
                continue;
            }
        };
        if existing.get(key) == Some(&state) {
            report.unchanged += 1;
            continue;
        }
        let job = Job {
            key: key.to_string(),
            path: path.to_path_buf(),
            state,
            existed: existing.contains_key(key),
        };
        if jobs.send(job).is_err() {
            break;
        }
    }
    report
}

/// Pictures are chosen by extension, ignoring case. Content is checked when decoding.
pub fn is_candidate(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn file_state(meta: &fs::Metadata) -> std::result::Result<FileState, String> {
    let modified = meta.modified().map_err(|e| e.to_string())?;
    let mtime_ns = match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_nanos()).unwrap_or(i64::MAX),
    };
    Ok(FileState {
        size: i64::try_from(meta.len()).unwrap_or(i64::MAX),
        mtime_ns,
    })
}

/// Decodes and preprocesses jobs until the walker is finished.
fn worker<P>(jobs: &Mutex<mpsc::Receiver<Job>>, done: mpsc::SyncSender<Prepared>, preprocess: &P)
where
    P: Fn(&RgbImage) -> spotcast_models::Result<Vec<f32>> + Sync,
{
    loop {
        let job = match jobs.lock() {
            Ok(rx) => rx.recv(),
            Err(_) => break,
        };
        let Ok(job) = job else { break };
        let outcome = match prepare(&job.path, preprocess) {
            Ok(input) => Prepared::Ready(job, input),
            Err(reason) => Prepared::Failed(job, reason),
        };
        if done.send(outcome).is_err() {
            break;
        }
    }
}

fn prepare<P>(path: &Path, preprocess: &P) -> std::result::Result<Vec<f32>, String>
where
    P: Fn(&RgbImage) -> spotcast_models::Result<Vec<f32>>,
{
    let image = decode_photo(path).map_err(|e| e.to_string())?;
    preprocess(&image.image).map_err(|e| e.to_string())
}

/// Prints progress at most once a second.
#[derive(Default)]
struct Reporter {
    last: Option<Instant>,
}

impl Reporter {
    fn tick(&mut self, line: impl FnOnce() -> String) {
        let now = Instant::now();
        if self
            .last
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
        {
            self.last = Some(now);
            eprintln!("{}", line());
        }
    }
}

/// Embeds batches on the main thread and writes them to the index.
struct Writer<'a, E, L> {
    store: &'a mut Store,
    opts: &'a Options,
    load: Option<L>,
    encoder: Option<E>,
    jobs: Vec<Job>,
    inputs: Vec<Vec<f32>>,
    /// Entries to delete with the next save: photos that changed and can no longer be read.
    deletes: Vec<String>,
    summary: Summary,
    reporter: Reporter,
}

impl<E, L> Writer<'_, E, L>
where
    E: PhotoEncoder,
    L: FnOnce() -> Result<E>,
{
    fn consume(&mut self, done: mpsc::Receiver<Prepared>) -> Result<()> {
        for item in done {
            match item {
                Prepared::Ready(job, input) => {
                    self.jobs.push(job);
                    self.inputs.push(input);
                    if self.jobs.len() == BATCH_SIZE {
                        self.flush()?;
                    }
                }
                Prepared::Failed(job, reason) => self.skip(job, reason),
            }
            self.reporter.tick(|| {
                format!(
                    "{} embedded, {} skipped so far",
                    self.summary.new + self.summary.updated,
                    self.summary.skipped.len()
                )
            });
        }
        self.flush()
    }

    /// Loads the model the first time it is needed, and records its settings.
    fn encoder(&mut self) -> Result<&mut E> {
        if self.encoder.is_none() {
            let load = self.load.take().context("the model was already loaded")?;
            let encoder = load()?;
            self.store.write_settings(
                &self.opts.model.to_string(),
                &self.opts.photo_precision.to_string(),
                encoder.dim(),
            )?;
            self.encoder = Some(encoder);
        }
        self.encoder.as_mut().context("the model is not loaded")
    }

    fn skip(&mut self, job: Job, reason: String) {
        if job.existed {
            self.summary.removed += 1;
            self.deletes.push(job.key.clone());
        }
        self.summary.skipped.push(Skipped {
            path: job.key,
            reason,
        });
    }

    /// Embeds the pending batch and saves it in one transaction. If the batch fails,
    /// each picture is retried alone so one bad picture does not lose the others.
    fn flush(&mut self) -> Result<()> {
        let jobs = std::mem::take(&mut self.jobs);
        let inputs = std::mem::take(&mut self.inputs);
        let mut rows: Vec<(Job, Embedding)> = Vec::with_capacity(jobs.len());
        let mut failed: Vec<(Job, String)> = Vec::new();
        if !jobs.is_empty() {
            let batch = preferred_batch_size(self.opts.model);
            let encoder = self.encoder()?;
            let mut vectors = Vec::with_capacity(inputs.len());
            let mut batched = true;
            for chunk in inputs.chunks(batch) {
                match encoder.embed(chunk) {
                    Ok(v) if v.len() == chunk.len() => vectors.extend(v),
                    _ => {
                        batched = false;
                        break;
                    }
                }
            }
            if batched {
                rows = jobs.into_iter().zip(vectors).collect();
            } else {
                for (job, input) in jobs.into_iter().zip(&inputs) {
                    match encoder.embed(std::slice::from_ref(input)) {
                        Ok(mut v) if v.len() == 1 => rows.push((job, v.remove(0))),
                        Ok(_) => failed.push((job, "the model returned no vector".to_string())),
                        Err(e) => failed.push((job, format!("{e:#}"))),
                    }
                }
            }
        }
        for (job, reason) in failed {
            self.skip(job, reason);
        }

        let upserts: Vec<Upsert<'_>> = rows
            .iter()
            .map(|(job, embedding)| Upsert {
                path: &job.key,
                state: job.state,
                vector: embedding.as_slice(),
            })
            .collect();
        let deletes: Vec<&str> = self.deletes.iter().map(String::as_str).collect();
        self.store.save(&upserts, &deletes)?;
        self.deletes.clear();

        for (job, _) in &rows {
            if job.existed {
                self.summary.updated += 1;
            } else {
                self.summary.new += 1;
            }
        }
        Ok(())
    }
}

/// Prints the summary and up to 20 skipped photos. Paths are escaped for the terminal.
pub fn print_summary(s: &Summary) {
    let embedded = s.new + s.updated;
    let secs = s.elapsed.as_secs_f64();
    let rate = if secs > 0.0 {
        embedded as f64 / secs
    } else {
        0.0
    };
    eprintln!(
        "new {}, updated {}, unchanged {}, removed {}, skipped {}",
        s.new,
        s.updated,
        s.unchanged,
        s.removed,
        s.skipped.len()
    );
    eprintln!("total time {secs:.1} s, {rate:.1} photos per second (new and updated)");
    if s.kept > 0 {
        eprintln!(
            "warning: the folder has no photos, but the index has {} entries under it. The folder may be an unmounted drive, so nothing was removed. Use --prune to remove them anyway.",
            s.kept
        );
    }
    if !s.skipped.is_empty() {
        eprintln!("skipped:");
        for item in s.skipped.iter().take(REPORT_LIMIT) {
            eprintln!(
                "  {}: {}",
                escape_control(&item.path),
                escape_control(&item.reason)
            );
        }
        if s.skipped.len() > REPORT_LIMIT {
            eprintln!("  and {} more", s.skipped.len() - REPORT_LIMIT);
        }
    }
    if !s.walk_errors.is_empty() {
        eprintln!(
            "{} problems reading the folder; entries were not removed because of them",
            s.walk_errors.len()
        );
        for e in s.walk_errors.iter().take(REPORT_LIMIT) {
            eprintln!("  {}", escape_control(e));
        }
    }
}

/// The `photos index` command.
#[derive(clap::Args)]
pub struct IndexArgs {
    /// Folder of photos. It is only read, never changed.
    pub dir: PathBuf,
    /// Remove index entries under DIR even when DIR has no photos at all.
    #[arg(long)]
    pub prune: bool,
    #[command(flatten)]
    pub common: ModelArgs,
}

pub fn run(args: IndexArgs) -> Result<()> {
    let common = args.common;
    let threads = resolve_threads(common.threads)?;
    let (model, photo_precision) = (common.model, common.photo_precision);
    warn_about_photo_precision(model, photo_precision);
    let root = fs::canonicalize(&args.dir)
        .with_context(|| format!("cannot open folder {}", args.dir.display()))?;
    if !root.is_dir() {
        bail!("{} is not a folder", args.dir.display());
    }
    let path = index_path(&common)?;
    let mut store = Store::create_or_open(&path)?;
    store.check_model(&model.to_string(), &photo_precision.to_string())?;

    let opts = Options {
        threads,
        model,
        photo_precision,
        prune: args.prune,
    };
    let load = || -> Result<ImageEncoder> {
        let models = model_store()?;
        eprintln!(
            "Checking the {model} ({photo_precision}) image model in {}. Any file that is missing is downloaded first and checked against its SHA-256 hash.",
            models.root().display()
        );
        let files = models.ensure_image(model, photo_precision, &mut download_progress())?;
        eprintln!("Loading the image model with {threads} threads");
        Ok(ImageEncoder::load(&files, threads)?)
    };
    let summary = index_folder(
        &mut store,
        &root,
        &opts,
        move |img: &RgbImage| spotcast_models::preprocess_image(model, img),
        load,
    )?;
    print_summary(&summary);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::photos::store::Settings;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Pictures whose green channel is this value make the fake model fail.
    const POISON: f32 = 13.0;

    struct FakeEncoder {
        embed_calls: Rc<Cell<usize>>,
    }

    impl PhotoEncoder for FakeEncoder {
        fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Embedding>> {
            self.embed_calls.set(self.embed_calls.get() + 1);
            if inputs.iter().any(|i| i[1] == POISON) {
                bail!("the fake model refuses this picture");
            }
            inputs
                .iter()
                .map(|i| Ok(Embedding::from_raw(i.clone())?))
                .collect()
        }

        fn dim(&self) -> usize {
            3
        }
    }

    fn fake_preprocess(img: &RgbImage) -> spotcast_models::Result<Vec<f32>> {
        let p = img.get_pixel(0, 0).0;
        Ok(vec![
            f32::from(p[0]) + 1.0,
            f32::from(p[1]) + 1.0,
            f32::from(p[2]) + 1.0,
        ])
    }

    fn write_png(path: &Path, w: u32, h: u32, rgb: [u8; 3]) {
        let raw: Vec<u8> = (0..w * h).flat_map(|_| rgb).collect();
        RgbImage::from_raw(w, h, raw).unwrap().save(path).unwrap();
    }

    fn opts() -> Options {
        Options {
            threads: 2,
            model: PhotoModel::ClipVitB32,
            photo_precision: Precision::Full,
            prune: false,
        }
    }

    /// Indexes `root` with the fake model. Returns the summary and the embed call count.
    fn index(store: &mut Store, root: &Path) -> (Summary, usize) {
        let calls = Rc::new(Cell::new(0));
        let c = calls.clone();
        let summary = index_folder(store, root, &opts(), fake_preprocess, move || {
            Ok(FakeEncoder { embed_calls: c })
        })
        .unwrap();
        (summary, calls.get())
    }

    fn new_index(dir: &Path) -> Store {
        Store::create_or_open(&dir.join("index.db")).unwrap()
    }

    fn photos_dir(tmp: &Path) -> PathBuf {
        let dir = tmp.join("photos");
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out: Vec<_> = walkdir(dir)
            .into_iter()
            .map(|p| {
                let bytes = fs::read(&p).unwrap();
                (p, bytes)
            })
            .collect();
        out.sort();
        out
    }

    fn walkdir(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.extend(walkdir(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    #[test]
    fn unchanged_files_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        write_png(&root.join("a.png"), 4, 4, [200, 10, 10]);
        write_png(&root.join("b.jpg.png"), 4, 4, [10, 200, 10]);
        let mut store = new_index(tmp.path());

        let (first, calls) = index(&mut store, &root);
        assert_eq!(first.new, 2);
        assert_eq!(calls, 1);

        let (second, calls) = index(&mut store, &root);
        assert_eq!(second.new + second.updated + second.removed, 0);
        assert_eq!(second.unchanged, 2);
        assert_eq!(calls, 0, "nothing should be embedded the second time");
    }

    #[test]
    fn empty_folder_keeps_entries_unless_pruned() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        write_png(&root.join("a.png"), 4, 4, [200, 10, 10]);
        write_png(&root.join("b.png"), 4, 4, [10, 200, 10]);
        let mut store = new_index(tmp.path());
        index(&mut store, &root);

        // The folder still exists but holds no photos, like an unmounted drive.
        fs::remove_file(root.join("a.png")).unwrap();
        fs::remove_file(root.join("b.png")).unwrap();
        let calls = Rc::new(Cell::new(0));
        let c = calls.clone();
        let kept = index_folder(&mut store, &root, &opts(), fake_preprocess, move || {
            Ok(FakeEncoder { embed_calls: c })
        })
        .unwrap();
        assert_eq!(kept.kept, 2);
        assert_eq!(kept.removed, 0);
        assert_eq!(store.photo_count().unwrap(), 2);

        let pruned = Options {
            prune: true,
            ..opts()
        };
        let summary = index_folder(&mut store, &root, &pruned, fake_preprocess, move || {
            Ok(FakeEncoder {
                embed_calls: Rc::new(Cell::new(0)),
            })
        })
        .unwrap();
        assert_eq!(summary.removed, 2);
        assert_eq!(summary.kept, 0);
        assert_eq!(store.photo_count().unwrap(), 0);
    }

    #[test]
    fn deleting_some_photos_removes_just_those() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        write_png(&root.join("a.png"), 4, 4, [200, 10, 10]);
        write_png(&root.join("b.png"), 4, 4, [10, 200, 10]);
        write_png(&root.join("c.png"), 4, 4, [10, 10, 200]);
        let mut store = new_index(tmp.path());
        index(&mut store, &root);

        fs::remove_file(root.join("b.png")).unwrap();
        let (summary, _) = index(&mut store, &root);
        assert_eq!(summary.removed, 1);
        assert_eq!(summary.kept, 0);
        let keys: Vec<String> = store.entries().unwrap().into_keys().collect();
        assert_eq!(keys.len(), 2);
        assert!(keys.iter().all(|k| !k.ends_with("b.png")));
    }

    #[test]
    fn changed_file_is_updated() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        let photo = root.join("a.png");
        write_png(&photo, 4, 4, [200, 10, 10]);
        let mut store = new_index(tmp.path());
        index(&mut store, &root);

        write_png(&photo, 5, 4, [10, 10, 200]);
        let (summary, _) = index(&mut store, &root);
        assert_eq!(summary.updated, 1);
        assert_eq!(summary.new, 0);
        assert_eq!(store.photo_count().unwrap(), 1);
    }

    #[test]
    fn deleted_file_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        write_png(&root.join("a.png"), 4, 4, [200, 10, 10]);
        write_png(&root.join("b.png"), 4, 4, [10, 200, 10]);
        let mut store = new_index(tmp.path());
        index(&mut store, &root);

        fs::remove_file(root.join("b.png")).unwrap();
        let (summary, _) = index(&mut store, &root);
        assert_eq!(summary.removed, 1);
        assert_eq!(store.photo_count().unwrap(), 1);
    }

    #[test]
    fn sibling_folder_with_shared_prefix_is_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        let sibling = tmp.path().join("photos2");
        fs::create_dir_all(&sibling).unwrap();
        let sibling = fs::canonicalize(sibling).unwrap();
        write_png(&sibling.join("kept.png"), 4, 4, [1, 2, 3]);
        write_png(&root.join("a.png"), 4, 4, [200, 10, 10]);
        write_png(&root.join("b.png"), 4, 4, [10, 200, 10]);
        let mut store = new_index(tmp.path());
        index(&mut store, &sibling);
        index(&mut store, &root);

        fs::remove_file(root.join("a.png")).unwrap();
        index(&mut store, &root);
        let entries = store.entries().unwrap();
        // b.png stays in the photos folder and kept.png stays in the sibling.
        assert_eq!(entries.len(), 2);
        assert!(entries.keys().any(|k| k.ends_with("kept.png")));
        assert!(entries.keys().any(|k| k.ends_with("b.png")));
        assert!(entries.keys().all(|k| !k.ends_with("a.png")));
    }

    #[test]
    fn corrupt_file_is_skipped_and_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        write_png(&root.join("good.png"), 4, 4, [200, 10, 10]);
        fs::write(root.join("bad.png"), b"definitely not a picture").unwrap();
        let mut store = new_index(tmp.path());

        let (summary, _) = index(&mut store, &root);
        assert_eq!(summary.new, 1);
        assert_eq!(summary.skipped.len(), 1);
        assert!(summary.skipped[0].path.ends_with("bad.png"));
        assert!(!summary.skipped[0].reason.is_empty());
    }

    #[test]
    fn failing_batch_falls_back_to_single_photos() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        write_png(&root.join("a.png"), 4, 4, [200, 10, 10]);
        write_png(&root.join("b.png"), 4, 4, [0, 12, 0]);
        write_png(&root.join("c.png"), 4, 4, [10, 10, 200]);
        let mut store = new_index(tmp.path());

        let (summary, calls) = index(&mut store, &root);
        assert_eq!(summary.new, 2, "the two good photos must be kept");
        assert_eq!(summary.skipped.len(), 1);
        assert!(summary.skipped[0].path.ends_with("b.png"));
        assert!(
            calls > 1,
            "the batch and then the single retries were embedded"
        );
    }

    #[test]
    fn unreadable_changed_photo_loses_its_old_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        let photo = root.join("a.png");
        write_png(&photo, 4, 4, [200, 10, 10]);
        let mut store = new_index(tmp.path());
        index(&mut store, &root);

        fs::write(&photo, b"now corrupt and longer than before").unwrap();
        let (summary, _) = index(&mut store, &root);
        assert_eq!(summary.removed, 1);
        assert_eq!(summary.skipped.len(), 1);
        assert_eq!(store.photo_count().unwrap(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn file_names_that_are_not_utf8_are_reported_and_skipped() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        let odd = std::ffi::OsStr::from_bytes(b"bad\xff.png");
        write_png(&root.join(odd), 4, 4, [1, 2, 3]);
        write_png(&root.join("ok.png"), 4, 4, [4, 5, 6]);
        let mut store = new_index(tmp.path());

        let (summary, _) = index(&mut store, &root);
        assert_eq!(summary.new, 1);
        assert_eq!(summary.skipped.len(), 1);
        assert!(summary.skipped[0].reason.contains("UTF-8"));
    }

    #[test]
    fn hidden_and_ignored_files_are_not_indexed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        fs::write(root.join(".gitignore"), "private.png\n").unwrap();
        write_png(&root.join("private.png"), 4, 4, [1, 1, 1]);
        write_png(&root.join(".hidden.png"), 4, 4, [1, 1, 1]);
        write_png(&root.join("shown.PNG"), 4, 4, [9, 9, 9]);
        let mut store = new_index(tmp.path());

        let (summary, _) = index(&mut store, &root);
        assert_eq!(summary.new, 1);
        let keys: Vec<String> = store.entries().unwrap().into_keys().collect();
        assert!(keys[0].ends_with("shown.PNG"));
    }

    #[test]
    fn model_is_not_loaded_when_nothing_needs_embedding() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        fs::write(root.join("notes.txt"), "not a photo").unwrap();
        let mut store = new_index(tmp.path());

        let loaded = Rc::new(Cell::new(false));
        let flag = loaded.clone();
        let summary = index_folder(&mut store, &root, &opts(), fake_preprocess, move || {
            flag.set(true);
            Ok(FakeEncoder {
                embed_calls: Rc::new(Cell::new(0)),
            })
        })
        .unwrap();
        assert_eq!(summary.new, 0);
        assert!(!loaded.get());
    }

    #[test]
    fn source_files_are_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let root = photos_dir(tmp.path());
        write_png(&root.join("a.png"), 4, 4, [200, 10, 10]);
        fs::write(root.join("bad.png"), b"corrupt").unwrap();
        let before = snapshot(&root);
        let mut store = new_index(tmp.path());

        index(&mut store, &root);
        index(&mut store, &root);
        assert_eq!(snapshot(&root), before);
    }

    #[test]
    fn index_file_is_private_on_unix() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("nested");
        let _store = Store::create_or_open(&dir.join("index.db")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = fs::metadata(dir.join("index.db")).unwrap().permissions();
            assert_eq!(file.mode() & 0o777, 0o600);
            let folder = fs::metadata(&dir).unwrap().permissions();
            assert_eq!(folder.mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn settings_mismatch_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = new_index(tmp.path());
        store.write_settings("clip", "full", 512).unwrap();
        assert!(store.check_model("siglip2", "full").is_err());
        assert!(store.check_model("clip", "int8").is_err());
        assert!(store.check_model("clip", "full").is_ok());
        assert!(store.write_settings("clip", "full", 768).is_err());
        assert_eq!(
            store.settings().unwrap(),
            Some(Settings {
                model: "clip".into(),
                photo_precision: "full".into(),
                dim: 512,
            })
        );
    }
}
