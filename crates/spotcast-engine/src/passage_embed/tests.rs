use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use spotcast_core::embed;
use spotcast_core::jobs::{self, JobKind};
use spotcast_core::passages::TokenCounter;
use spotcast_core::queue::{ClaimedJob, Queue, SaveFn, Step};
use spotcast_core::text::{self, Section};
use spotcast_core::{Error as CoreError, PowerSource, SystemClock};

use super::*;

/// Runs once to be called as a hook from inside the counter, for a race test.
type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// Words are tokens. The exact count is `factor` times the words of a text.
struct Words {
    hook: Hook,
}

impl TokenCounter for Words {
    fn token_spans(&self, text: &str) -> spotcast_core::Result<Vec<Range<usize>>> {
        if let Some(hook) = lock(&self.hook).take() {
            hook();
        }
        let mut out = Vec::new();
        let mut start = None;
        for (i, c) in text.char_indices() {
            match (c.is_whitespace(), start) {
                (true, Some(s)) => {
                    out.push(s..i);
                    start = None;
                }
                (false, None) => start = Some(i),
                _ => {}
            }
        }
        if let Some(s) = start {
            out.push(s..text.len());
        }
        Ok(out)
    }

    fn overhead(&self) -> usize {
        2
    }
}

struct Fake {
    counter: Words,
    factor: usize,
    dim: usize,
    embeds: Arc<AtomicUsize>,
}

impl PassageModel for Fake {
    fn counter(&self) -> &dyn TokenCounter {
        &self.counter
    }

    fn exact_tokens(&self, text: &str) -> Result<usize, String> {
        Ok(text.split_whitespace().count() * self.factor)
    }

    fn prefix_tokens(&self) -> usize {
        2
    }

    fn embed(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        if passages.iter().any(|p| p.contains("BAD")) {
            return Err("refused".to_string());
        }
        self.embeds.fetch_add(passages.len(), Ordering::SeqCst);
        Ok(passages
            .iter()
            .map(|p| {
                if p.contains("ZERO") {
                    vec![0.0; self.dim]
                } else {
                    (0..self.dim)
                        .map(|i| {
                            if i == 0 {
                                1.0
                            } else {
                                p.len() as f32 + i as f32
                            }
                        })
                        .collect()
                }
            })
            .collect())
    }
}

struct Source {
    key: String,
    dim: usize,
    factor: usize,
    installed: AtomicBool,
    fail_load: AtomicBool,
    loads: AtomicUsize,
    embeds: Arc<AtomicUsize>,
    hook: Hook,
}

impl Source {
    fn new(key: &str, dim: usize) -> Arc<Self> {
        Arc::new(Self {
            key: key.to_string(),
            dim,
            factor: 1,
            installed: AtomicBool::new(true),
            fail_load: AtomicBool::new(false),
            loads: AtomicUsize::new(0),
            embeds: Arc::new(AtomicUsize::new(0)),
            hook: Arc::new(Mutex::new(None)),
        })
    }
}

impl PassageModelSource for Source {
    fn key(&self) -> &str {
        &self.key
    }

    fn installed(&self) -> bool {
        self.installed.load(Ordering::SeqCst)
    }

    fn load(&self) -> Result<Box<dyn PassageModel>, String> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        if self.fail_load.load(Ordering::SeqCst) {
            return Err("broken".to_string());
        }
        Ok(Box::new(Fake {
            counter: Words {
                hook: self.hook.clone(),
            },
            factor: self.factor,
            dim: self.dim,
            embeds: self.embeds.clone(),
        }))
    }
}

/// Counts the runs of a text handler that does nothing, to see the order of work.
struct Texty {
    runs: AtomicUsize,
}

impl JobHandler for Texty {
    fn kind(&self) -> JobKind {
        JobKind::Text
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<Result<SaveFn, JobError>> {
        self.runs.fetch_add(jobs.len(), Ordering::SeqCst);
        jobs.iter().map(|_| Ok(nothing())).collect()
    }
}

struct NoBattery;

impl PowerSource for NoBattery {
    fn on_battery(&self) -> bool {
        false
    }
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

    fn file(&self, name: &str) -> i64 {
        let path = self.dir.path().join(name).display().to_string();
        self.db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (1, ?1, ?2, 'text', 1, 1)",
                    (path, name),
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap()
    }

    /// Stores the text of a file as the text job does, with one section per text.
    fn store(&self, file: i64, texts: &[&str], hash: u8) {
        let sections: Vec<Section> = texts
            .iter()
            .map(|t| Section {
                text: t.to_string(),
                ..Section::default()
            })
            .collect();
        self.db
            .write(|tx| text::store(tx, file, Some(&[hash]), &sections))
            .unwrap();
    }

    fn handler(&self, source: &Arc<Source>, budget: Duration) -> Arc<EmbedHandler> {
        Arc::new(EmbedHandler::with_slice_budget(
            self.db.clone(),
            source.clone(),
            UNLOAD_AFTER,
            budget,
        ))
    }

    fn queue(&self, handlers: Vec<Arc<dyn JobHandler>>) -> Queue {
        Queue::new(
            self.db.clone(),
            handlers,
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

    /// The state and attempts of the embed job of a file, if there is one.
    fn embed_job(&self, file: i64) -> Option<(String, i64, i64)> {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT state, attempts, not_before FROM jobs WHERE file_id = ?1 AND kind = 'embed'",
                [file],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok()
    }

    fn texts(&self) -> Vec<String> {
        let conn = self.db.reader().unwrap();
        let mut stmt = conn
            .prepare("SELECT s.text, p.start_byte, p.end_byte FROM passages p JOIN sections s ON s.id = p.section_id ORDER BY p.id")
            .unwrap();
        stmt.query_map([], |r| {
            let text: String = r.get(0)?;
            let (a, b): (i64, i64) = (r.get(1)?, r.get(2)?);
            Ok(text[a as usize..b as usize].to_string())
        })
        .unwrap()
        .map(|t| t.unwrap())
        .collect()
    }
}

fn ran(step: Result<Step, CoreError>) {
    assert!(matches!(step.unwrap(), Step::Ran { .. }), "expected a run");
}

#[test]
fn a_stored_file_is_cut_and_embedded_in_one_run() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let file = h.file("a.txt");
    h.store(file, &["one two", "three four five"], 1);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(queue.run_once());
    assert_eq!(h.count("SELECT count(*) FROM passages"), 2);
    assert_eq!(
        h.count("SELECT count(*) FROM passage_vectors WHERE model = 'fake/v1'"),
        2
    );
    assert_eq!(h.count("SELECT done FROM embedded_files"), 1);
    assert_eq!(h.count("SELECT count(*) FROM jobs"), 0);
    assert_eq!(queue.run_once().unwrap(), Step::Idle { next_due: None });
}

#[test]
fn ocr_text_with_stray_labels_gets_no_passages_and_is_done() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let picture = h.file("a.png");
    h.db.write(|tx| {
        tx.execute("UPDATE files SET kind = 'image' WHERE id = ?1", [picture])?;
        Ok(())
    })
    .unwrap();
    h.store(picture, &["A", "8037 8037"], 1);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(queue.run_once());
    assert_eq!(h.count("SELECT count(*) FROM passages"), 0);
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 0);
    assert_eq!(h.count("SELECT done FROM embedded_files"), 1);
    assert_eq!(h.count("SELECT count(*) FROM jobs"), 0);
    assert_eq!(queue.run_once().unwrap(), Step::Idle { next_due: None });
}

#[test]
fn ocr_text_with_three_words_is_embedded() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let picture = h.file("b.png");
    h.db.write(|tx| {
        tx.execute("UPDATE files SET kind = 'image' WHERE id = ?1", [picture])?;
        Ok(())
    })
    .unwrap();
    h.store(picture, &["STOP ahead here"], 1);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(queue.run_once());
    assert_eq!(h.count("SELECT count(*) FROM passages"), 1);
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 1);
}

#[test]
fn many_passages_take_several_runs_and_no_work_is_repeated() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let big = h.file("big.txt");
    let other = h.file("other.txt");
    let texts: Vec<String> = (0..40).map(|i| format!("section {i}")).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    h.store(big, &refs, 1);
    let texty = Arc::new(Texty {
        runs: AtomicUsize::new(0),
    });
    let queue = h.queue(vec![h.handler(&source, Duration::ZERO), texty.clone()]);

    // Cut and the first 16 passages, then it stops early.
    ran(queue.run_once());
    assert_eq!(source.embeds.load(Ordering::SeqCst), 16);
    let job = h.embed_job(big).unwrap();
    assert_eq!(
        (job.0.as_str(), job.1),
        ("queued", 0),
        "no attempt is counted"
    );
    assert_eq!(h.count("SELECT done FROM embedded_files"), 0);

    // Text work queued meanwhile runs before the file goes on.
    h.db.write(|tx| jobs::enqueue(tx, other, JobKind::Text, 0))
        .unwrap();
    ran(queue.run_once());
    assert_eq!(texty.runs.load(Ordering::SeqCst), 1);
    assert_eq!(source.embeds.load(Ordering::SeqCst), 16);

    ran(queue.run_once());
    assert_eq!(source.embeds.load(Ordering::SeqCst), 32);
    ran(queue.run_once());
    assert_eq!(
        source.embeds.load(Ordering::SeqCst),
        40,
        "nothing embedded twice"
    );
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 40);
    assert_eq!(h.count("SELECT done FROM embedded_files"), 1);
    assert!(h.embed_job(big).is_none());
    assert_eq!(
        h.count("SELECT count(*) FROM passages"),
        40,
        "cut only once"
    );
}

#[test]
fn a_restart_half_way_continues_where_it_stopped() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let file = h.file("a.txt");
    let texts: Vec<String> = (0..40).map(|i| format!("part {i}")).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    h.store(file, &refs, 1);
    let first = h.queue(vec![h.handler(&source, Duration::ZERO)]);
    ran(first.run_once());
    drop(first);

    let second = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(second.run_once());
    assert_eq!(second.run_once().unwrap(), Step::Idle { next_due: None });
    assert_eq!(source.embeds.load(Ordering::SeqCst), 40);
    assert_eq!(h.count("SELECT count(*) FROM passages"), 40);
    assert_eq!(h.count("SELECT done FROM embedded_files"), 1);
}

#[test]
fn a_file_rewritten_between_reading_and_saving_stores_nothing_stale() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let file = h.file("a.txt");
    h.store(file, &["old words"], 1);
    let db = h.db.clone();
    *lock(&source.hook) = Some(Box::new(move || {
        let sections = vec![Section {
            text: "new words".to_string(),
            ..Section::default()
        }];
        db.write(|tx| text::store(tx, file, Some(&[2]), &sections))
            .unwrap();
    }));
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(queue.run_once());
    // Nothing from the old sections was saved, and the new text is queued again.
    assert_eq!(h.count("SELECT count(*) FROM passages"), 0);
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 0);
    assert_eq!(h.count("SELECT count(*) FROM embedded_files"), 0);
    let job = h.embed_job(file).unwrap();
    assert_eq!((job.0.as_str(), job.1), ("queued", 0));

    ran(queue.run_once());
    assert_eq!(h.texts(), ["new words"]);
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 1);
}

#[test]
fn one_bad_passage_fails_the_file_after_the_good_ones_are_saved() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let file = h.file("a.txt");
    h.store(file, &["fine one", "BAD two", "fine three"], 1);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(queue.run_once());
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 2);
    // The job is failed, but a meaning job is not counted as a failed file.
    assert_eq!(queue.status().unwrap().failed, 0);
    let job = h.embed_job(file).unwrap();
    assert_eq!((job.0.as_str(), job.1), ("failed", 1));
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors WHERE passage_id IN \
        (SELECT p.id FROM passages p JOIN sections s ON s.id = p.section_id WHERE s.text LIKE '%BAD%')"), 0);
}

#[test]
fn a_vector_the_model_gives_as_zero_fails_that_passage() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let file = h.file("a.txt");
    h.store(file, &["ZERO text", "fine"], 1);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(queue.run_once());
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 1);
    assert_eq!(h.embed_job(file).unwrap().0, "failed");
}

#[test]
fn a_passage_the_exact_count_finds_too_long_is_cut_again_and_nothing_is_lost() {
    let h = Harness::new();
    let mut source = Source::new("fake/v1", 3);
    Arc::get_mut(&mut source).unwrap().factor = 4;
    let source = source;
    let file = h.file("a.txt");
    let words: Vec<String> = (0..300).map(|i| format!("w{i}")).collect();
    h.store(file, &[&words.join(" ")], 1);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(queue.run_once());

    let passages = h.texts();
    assert!(passages.len() > 4, "{} passages", passages.len());
    for p in &passages {
        // At most 256 exact tokens, at 4 per word.
        assert!(p.split_whitespace().count() <= 64, "{p:?}");
    }
    for w in &words {
        assert!(
            passages
                .iter()
                .any(|p| p.split_whitespace().any(|x| x == w)),
            "{w} is in no passage"
        );
    }
    assert_eq!(
        h.count("SELECT count(*) FROM passage_vectors"),
        passages.len() as i64
    );
}

#[test]
fn a_failed_load_is_temporary_and_the_file_is_tried_again() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    source.fail_load.store(true, Ordering::SeqCst);
    let file = h.file("a.txt");
    h.store(file, &["words"], 1);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    ran(queue.run_once());
    let job = h.embed_job(file).unwrap();
    assert_eq!(job.0, "queued");
    assert!(job.2 > 0, "retried after a delay");
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 0);
    let failures = queue.failures(10).unwrap();
    assert!(
        failures.is_empty(),
        "a temporary failure is not listed as failed yet"
    );
}

#[test]
fn a_missing_model_leaves_jobs_blocked_until_it_is_installed() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    source.installed.store(false, Ordering::SeqCst);
    let file = h.file("a.txt");
    h.store(file, &["words"], 1);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    assert_eq!(queue.run_once().unwrap(), Step::Idle { next_due: None });
    assert_eq!(queue.status().unwrap().waiting_meaning, 1);
    assert_eq!(h.embed_job(file).unwrap().0, "queued");
    assert_eq!(source.loads.load(Ordering::SeqCst), 0);

    source.installed.store(true, Ordering::SeqCst);
    queue.wake();
    ran(queue.run_once());
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 1);
    assert_eq!(queue.status().unwrap().waiting_meaning, 0);
}

#[test]
fn the_model_is_freed_after_it_has_been_idle() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let file = h.file("a.txt");
    h.store(file, &["words"], 1);
    let handler = Arc::new(EmbedHandler::new(
        h.db.clone(),
        source.clone(),
        Duration::from_millis(50),
    ));
    let queue = h.queue(vec![handler.clone()]);
    ran(queue.run_once());
    assert!(handler.model_loaded());
    assert_eq!(
        handler.idle(Duration::from_millis(10)),
        Some(Duration::from_millis(40))
    );
    assert!(handler.model_loaded());
    assert_eq!(handler.idle(Duration::from_millis(60)), None);
    assert!(!handler.model_loaded());
}

#[test]
fn changing_the_model_key_never_mixes_vectors() {
    use crate::passage_index::PassageIndex;

    let h = Harness::new();
    let a = Source::new("model-a/v1", 3);
    let b = Source::new("model-b/v1", 2);
    let first = h.file("first.txt");
    let second = h.file("second.txt");
    let texts: Vec<String> = (0..20).map(|i| format!("part {i}")).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    h.store(first, &refs, 1);
    h.store(second, &refs, 2);
    let old = h.queue(vec![h.handler(&a, SLICE_BUDGET)]);
    while let Step::Ran { .. } = old.run_once().unwrap() {}
    assert_eq!(
        h.count("SELECT count(*) FROM passage_vectors WHERE model = 'model-a/v1'"),
        40
    );

    // A new key is queued at start, as the engine does.
    h.db.write(|tx| embed::enqueue_missing(tx, "model-b/v1"))
        .unwrap();
    let index_a = PassageIndex::new("model-a/v1");
    let index_b = PassageIndex::new("model-b/v1");
    let query_a = [1.0_f32, 0.0, 0.0];
    let query_b = [1.0_f32, 0.0];
    let never = || false;
    {
        let conn = h.db.reader().unwrap();
        index_a.refresh(&conn).unwrap();
        assert_eq!(
            index_a
                .search(&conn, &query_a, 2, -1.0, None, &never)
                .unwrap()
                .len(),
            2
        );
    }

    // Re-embedding with B, one slice per run, so the runs are seen in between.
    let new = h.queue(vec![h.handler(&b, Duration::ZERO)]);
    let mut runs = 0;
    while let Step::Ran { .. } = new.run_once().unwrap() {
        runs += 1;
        // In between, each index returns only passages that have a vector of its own model.
        // Files not yet re-embedded keep their A vectors, so A may still have hits.
        let conn = h.db.reader().unwrap();
        index_a.refresh(&conn).unwrap();
        index_b.refresh(&conn).unwrap();
        for (index, query, model) in [
            (&index_a, &query_a[..], "model-a/v1"),
            (&index_b, &query_b[..], "model-b/v1"),
        ] {
            for hit in index.search(&conn, query, 2, -1.0, None, &never).unwrap() {
                let count: i64 = conn
                    .query_row(
                        "SELECT count(*) FROM passage_vectors WHERE passage_id = ?1 AND model = ?2",
                        (hit.passage_id, model),
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(count, 1, "{model} returned a passage without its vector");
            }
        }
    }
    assert!(runs >= 3);
    // At the end: only B vectors, each of B's length, for every passage.
    assert_eq!(
        h.count("SELECT count(*) FROM passage_vectors WHERE model = 'model-a/v1'"),
        0
    );
    assert_eq!(
        h.count("SELECT count(*) FROM passage_vectors WHERE model = 'model-b/v1'"),
        40
    );
    assert_eq!(
        h.count("SELECT count(*) FROM passage_vectors WHERE length(vector) <> 2"),
        0
    );
    let conn = h.db.reader().unwrap();
    index_b.refresh(&conn).unwrap();
    assert_eq!(
        index_b
            .search(&conn, &query_b, 5, -1.0, None, &never)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn a_bad_passage_in_one_file_does_not_stop_the_others() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let a = h.file("a.txt");
    let b = h.file("b.txt");
    let c = h.file("c.txt");
    h.store(a, &["fine", "BAD"], 1);
    h.store(b, &["bee one", "bee two"], 2);
    h.store(c, &["sea one"], 3);
    let queue = h.queue(vec![h.handler(&source, SLICE_BUDGET)]);
    while let Step::Ran { .. } = queue.run_once().unwrap() {}
    assert_eq!(h.embed_job(a).unwrap().0, "failed");
    for file in [b, c] {
        assert_eq!(
            h.count(&format!(
                "SELECT done FROM embedded_files WHERE file_id = {file}"
            )),
            1
        );
        assert!(h.embed_job(file).is_none());
    }
    // Each file has the vectors of its own passages, and only those.
    assert_eq!(
        h.count(&format!(
            "SELECT count(*) FROM passage_vectors v JOIN passages p ON p.id = v.passage_id \
             JOIN sections s ON s.id = p.section_id WHERE s.file_id = {b}"
        )),
        2
    );
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 4);
}

#[test]
fn a_bad_passage_does_not_lose_the_rest_of_its_file_even_with_zero_budget() {
    let h = Harness::new();
    let source = Source::new("fake/v1", 3);
    let file = h.file("a.txt");
    let texts: Vec<String> = (0..40)
        .map(|i| {
            if i == 0 {
                "BAD start".to_string()
            } else {
                format!("part {i}")
            }
        })
        .collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    h.store(file, &refs, 1);
    let queue = h.queue(vec![h.handler(&source, Duration::ZERO)]);
    let mut runs = 0;
    while let Step::Ran { .. } = queue.run_once().unwrap() {
        runs += 1;
        assert!(runs < 50, "the file never ends");
    }
    // Every good passage has its vector; the bad one is left, and the job failed for good.
    assert_eq!(h.count("SELECT count(*) FROM passage_vectors"), 39);
    assert_eq!(h.embed_job(file).unwrap().0, "failed");
    assert_eq!(h.count("SELECT done FROM embedded_files"), 0);
}
