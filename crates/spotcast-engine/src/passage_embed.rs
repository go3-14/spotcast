//! Embed jobs: the vectors of document passages, for meaning search. The model is loaded
//! on demand and freed when the queue has been idle, as for photos. See "Embedding
//! passages" in `docs/ENGINE.md`.

use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use spotcast_core::embed::{self, SectionText};
use spotcast_core::passages::{self, ChunkConfig, TokenCounter};
use spotcast_core::queue::Stopping;
use spotcast_core::queue::{ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_core::vectors::Quantized;
use spotcast_core::{Database, Error as CoreError, JobKind};

/// Passages embedded in one write.
pub const SLICE: usize = 16;
/// A run stops after this much work, if passages are left, so that shutdown and pause stay quick.
pub const SLICE_BUDGET: Duration = Duration::from_secs(2);
/// The model is freed this long after the last embed job, unless asked sooner.
pub const UNLOAD_AFTER: Duration = Duration::from_secs(60);
/// Tokens kept for a heading, which is cut to at most this many.
const HEADING_TOKENS: usize = 32;
/// Room for the line end between a heading and its passage.
const LINE_END_TOKENS: usize = 1;
/// The most content tokens a stored passage may have, as the model reads it.
const MAX_PASSAGE_TOKENS: usize = 256;
/// Passages are never cut smaller than this again.
const MIN_PIECE_TOKENS: usize = 16;
const LOAD_FAILED: &str = "the text model could not be loaded";
const CANNOT_READ: &str = "the text model could not read a passage of this file";
const TOO_LONG: &str = "a passage of this file is too long for the text model";

/// A model that turns passages into vectors. Errors must not contain text or file names.
pub trait PassageModel: Send {
    /// Approximate spans of the tokens, used to cut text.
    fn counter(&self) -> &dyn TokenCounter;
    /// The exact number of content tokens of a text, without the model's prefix.
    fn exact_tokens(&self, text: &str) -> Result<usize, String>;
    /// Tokens of the model's own prefix, such as "passage: ".
    fn prefix_tokens(&self) -> usize;
    /// One vector per passage, in order. Adds the prefix itself.
    fn embed(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, String>;
}

/// Where a passage model comes from. A new model, or a new way of cutting, needs a new key:
/// the vectors of two keys are never mixed.
pub trait PassageModelSource: Send + Sync {
    /// For example "e5-small/int8/v1".
    fn key(&self) -> &str;
    /// True if the model's files are on disk. A few file checks, no hashing, no network.
    fn installed(&self) -> bool;
    fn load(&self) -> Result<Box<dyn PassageModel>, String>;
}

/// Runs embed jobs. One job is one file: its passages are cut, then embedded in slices.
pub struct EmbedHandler {
    db: Arc<Database>,
    source: Arc<dyn PassageModelSource>,
    unload_after: Duration,
    slice_budget: Duration,
    model: Mutex<Option<Box<dyn PassageModel>>>,
    stop: Stopping,
}

impl EmbedHandler {
    /// Makes the handler give up its slow work when `stop` is set.
    pub fn with_stop(mut self, stop: Stopping) -> Self {
        self.stop = stop;
        self
    }

    pub fn new(
        db: Arc<Database>,
        source: Arc<dyn PassageModelSource>,
        unload_after: Duration,
    ) -> Self {
        Self::with_slice_budget(db, source, unload_after, SLICE_BUDGET)
    }

    /// Like `new`, with another work budget per run. Tests use zero, so every slice is its own run.
    pub fn with_slice_budget(
        db: Arc<Database>,
        source: Arc<dyn PassageModelSource>,
        unload_after: Duration,
        slice_budget: Duration,
    ) -> Self {
        Self {
            db,
            source,
            unload_after,
            slice_budget,
            model: Mutex::new(None),
            stop: Stopping::default(),
        }
    }

    pub fn model_loaded(&self) -> bool {
        lock(&self.model).is_some()
    }

    fn run_one(&self, job: &ClaimedJob) -> Result<SaveFn, JobError> {
        let started = Instant::now();
        let file_id = job.file.id;
        let key = self.source.key().to_string();
        let conn = self
            .db
            .reader()
            .map_err(|_| temporary("the index could not be read"))?;
        let cut = embed::cut_state(&conn, file_id).map_err(core_error)?;
        let mut slot = lock(&self.model);
        match cut {
            Some((model, done)) if model == key => {
                if done {
                    return Ok(nothing());
                }
            }
            _ => {
                if !self.cut(&conn, &mut slot, file_id, &key)? {
                    return Ok(nothing());
                }
            }
        }
        // Embed in slices, in id order, each passage once per run. A passage that fails is
        // skipped for the rest of this run and tried again by a later one. The run stops early
        // only after it has saved a new vector, so every run makes progress.
        let mut after = 0;
        let mut saved_new = false;
        let mut failed_any = false;
        loop {
            let ids = embed::pending_ids(&conn, &key, file_id, after, SLICE).map_err(core_error)?;
            let Some(&last) = ids.last() else {
                if failed_any {
                    return Err(permanent(CANNOT_READ));
                }
                let done_key = key.clone();
                return Ok(Box::new(move |tx| embed::mark_done(tx, file_id, &done_key)));
            };
            if saved_new && started.elapsed() >= self.slice_budget {
                return Err(JobError::Unfinished);
            }
            if self.stop.is_set() {
                return Err(match saved_new {
                    true => JobError::Unfinished,
                    false => JobError::Stopped,
                });
            }
            after = last;
            let model = ensure_loaded(&self.source, &mut slot)?;
            let items = read_passages(&conn, model.as_ref(), &ids)?;
            let (vectors, failed) = embed_slice(model.as_mut(), &items);
            self.db
                .write(|tx| embed::save_vectors(tx, &key, &vectors))
                .map_err(|_| temporary("the vectors could not be saved"))?;
            saved_new |= !vectors.is_empty();
            failed_any |= failed;
        }
    }

    /// Cuts every section of the file into passages and stores them, unless the sections
    /// changed meanwhile. Returns false if they did, so this run saves nothing.
    fn cut(
        &self,
        conn: &rusqlite::Connection,
        slot: &mut Option<Box<dyn PassageModel>>,
        file_id: i64,
        key: &str,
    ) -> Result<bool, JobError> {
        let sections = embed::sections_of(conn, file_id).map_err(core_error)?;
        if sections.is_empty() {
            return Ok(false);
        }
        let model = ensure_loaded(&self.source, slot)?;
        let mut cuts = Vec::with_capacity(sections.len());
        for section in &sections {
            let ranges = cut_section(model.as_ref(), section)?;
            cuts.push((section.id, ranges));
        }
        let expected: Vec<i64> = sections.iter().map(|s| s.id).collect();
        self.db
            .write(|tx| embed::save_passages(tx, file_id, key, &expected, &cuts))
            .map_err(|_| temporary("the passages could not be saved"))
    }
}

impl JobHandler for EmbedHandler {
    fn kind(&self) -> JobKind {
        JobKind::Embed
    }

    fn ready(&self) -> bool {
        self.source.installed()
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<Result<SaveFn, JobError>> {
        jobs.iter().map(|job| self.run_one(job)).collect()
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

fn nothing() -> SaveFn {
    Box::new(|_| Ok(()))
}

fn temporary(message: &str) -> JobError {
    JobError::Temporary(message.to_string())
}

fn permanent(message: &str) -> JobError {
    JobError::Permanent(message.to_string())
}

fn core_error(e: CoreError) -> JobError {
    temporary(&format!("the index could not be read ({e})"))
}

/// The model, loaded if it is not yet. A failed load is temporary.
fn ensure_loaded<'a>(
    source: &Arc<dyn PassageModelSource>,
    slot: &'a mut Option<Box<dyn PassageModel>>,
) -> Result<&'a mut Box<dyn PassageModel>, JobError> {
    if slot.is_none() {
        *slot = Some(source.load().map_err(|_| temporary(LOAD_FAILED))?);
    }
    slot.as_mut().ok_or_else(|| temporary(LOAD_FAILED))
}

/// The heading as the model reads it: its first `HEADING_TOKENS` tokens. None if blank.
fn heading_of(section: &SectionText) -> Option<&str> {
    section
        .heading
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
}

/// The text that is embedded for a passage: the short heading, a line end, the passage.
fn embedded_text(
    counter: &dyn TokenCounter,
    heading: Option<&str>,
    text: &str,
) -> Result<String, JobError> {
    let Some(heading) = heading else {
        return Ok(text.to_string());
    };
    let spans = counter
        .token_spans(heading)
        .map_err(|_| permanent("a heading of this file could not be counted"))?;
    let short = match spans.get(HEADING_TOKENS - 1) {
        Some(last) if spans.len() > HEADING_TOKENS => heading[..last.end].trim_end(),
        _ => heading,
    };
    Ok(format!("{short}\n{text}"))
}

/// The byte ranges of the passages of one section. Each range is checked with the
/// model's exact count, and cut again in halves while it is too long.
fn cut_section(
    model: &dyn PassageModel,
    section: &SectionText,
) -> Result<Vec<Range<usize>>, JobError> {
    // OCR text with too few words gets no passages: it is done with nothing to embed.
    if section.read_by_ocr && !embed::enough_ocr_words(&section.text) {
        return Ok(Vec::new());
    }
    let heading = heading_of(section);
    let prefix = model.prefix_tokens() + heading.map_or(0, |_| HEADING_TOKENS + LINE_END_TOKENS);
    let mut out = Vec::new();
    fit(
        model,
        &section.text,
        0,
        prefix,
        MAX_PASSAGE_TOKENS,
        &mut out,
    )?;
    Ok(out)
}

/// Splits `text` with at most `max` tokens a passage. A passage the exact count finds too
/// long is split again with half the size, down to a floor. Nothing is cut silently.
fn fit(
    model: &dyn PassageModel,
    text: &str,
    base: usize,
    prefix: usize,
    max: usize,
    out: &mut Vec<Range<usize>>,
) -> Result<(), JobError> {
    let config = ChunkConfig {
        max_tokens: max,
        overlap_tokens: (max / 4).min(ChunkConfig::default().overlap_tokens),
        ..ChunkConfig::default()
    };
    let ranges = passages::split(text, model.counter(), &config, prefix)
        .map_err(|_| permanent("the text of this file could not be split"))?;
    for range in ranges {
        let piece = &text[range.clone()];
        let tokens = model
            .exact_tokens(piece)
            .map_err(|_| permanent(CANNOT_READ))?;
        if tokens <= MAX_PASSAGE_TOKENS {
            out.push(base + range.start..base + range.end);
        } else if max / 2 < MIN_PIECE_TOKENS {
            return Err(permanent(TOO_LONG));
        } else {
            fit(model, piece, base + range.start, prefix, max / 2, out)?;
        }
    }
    Ok(())
}

/// Reads the texts of passages to embed. A passage deleted meanwhile is left out.
fn read_passages(
    conn: &rusqlite::Connection,
    model: &dyn PassageModel,
    ids: &[i64],
) -> Result<Vec<(i64, String)>, JobError> {
    let mut items = Vec::with_capacity(ids.len());
    for &id in ids {
        match passages::text_of(conn, id) {
            Ok(passage) => {
                let text =
                    embedded_text(model.counter(), passage.heading.as_deref(), &passage.text)?;
                items.push((id, text));
            }
            Err(CoreError::NotFound(_)) => {}
            Err(_) => return Err(permanent(CANNOT_READ)),
        }
    }
    Ok(items)
}

/// Embeds a slice in one call. If that fails, each passage is tried alone. Returns the
/// vectors that worked, and whether some passage failed for good.
fn embed_slice(
    model: &mut dyn PassageModel,
    items: &[(i64, String)],
) -> (Vec<(i64, Quantized)>, bool) {
    let mut out = Vec::new();
    let mut failed = false;
    let inputs: Vec<&str> = items.iter().map(|(_, t)| t.as_str()).collect();
    match model.embed(&inputs) {
        Ok(vectors) if vectors.len() == items.len() => {
            for ((id, _), vector) in items.iter().zip(vectors) {
                match Quantized::from_unit(&vector) {
                    Some(q) => out.push((*id, q)),
                    None => failed = true,
                }
            }
        }
        _ => {
            for (id, text) in items {
                match model.embed(&[text.as_str()]) {
                    Ok(mut vectors) if vectors.len() == 1 => {
                        match Quantized::from_unit(&vectors.swap_remove(0)) {
                            Some(q) => out.push((*id, q)),
                            None => failed = true,
                        }
                    }
                    _ => failed = true,
                }
            }
        }
    }
    (out, failed)
}

#[cfg(test)]
mod tests;
