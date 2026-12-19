//! The text half of the photo model, shared by all connections.
//!
//! One thread owns the model. It loads it on the first request, answers requests
//! and drops it after a while without one. While nothing is loaded the thread
//! sleeps with no timer; while loaded it sleeps until the unload time.

use std::collections::VecDeque;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often a waiting caller looks at its cancel flag.
const POLL: Duration = Duration::from_millis(10);
/// Query vectors kept for repeated searches.
const CACHE_SIZE: usize = 64;
/// How long after a failure the model is not loaded again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

pub(crate) trait TextModel: Send {
    fn embed(&mut self, text: &str) -> Result<Vec<f32>, String>;
}

pub(crate) trait TextModelSource: Send + Sync {
    /// A few file checks. No hashing and no network.
    fn installed(&self) -> bool;
    fn load(&self) -> Result<Box<dyn TextModel>, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QueryModelError {
    NotInstalled,
    Failed(String),
}

impl fmt::Display for QueryModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => f.write_str("the photo search model is not installed"),
            Self::Failed(why) => write!(f, "the photo search model failed: {why}"),
        }
    }
}

impl std::error::Error for QueryModelError {}

/// What a caller is waiting for.
enum Answer {
    Vector(Arc<Vec<f32>>),
    Failed(String),
    /// The model was stopped.
    Stopped,
}

struct Slot {
    answer: Mutex<Option<Answer>>,
    ready: Condvar,
    /// Set by the caller when it stops waiting.
    abandoned: AtomicBool,
}

impl Slot {
    fn give(&self, answer: Answer) {
        *lock(&self.answer) = Some(answer);
        self.ready.notify_all();
    }
}

struct Request {
    text: String,
    slot: Arc<Slot>,
}

#[derive(Default)]
struct State {
    /// The newest request is last.
    queue: VecDeque<Request>,
    warm: bool,
    stop: bool,
}

struct Shared {
    source: Arc<dyn TextModelSource>,
    unload_after: Duration,
    retry_after: Duration,
    state: Mutex<State>,
    wake: Condvar,
    loaded: AtomicBool,
    /// Most recent last. Only filled while the model is loaded.
    cache: Mutex<VecDeque<(String, Arc<Vec<f32>>)>>,
}

pub(crate) struct QueryModel {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The cache key. The text itself never leaves memory.
fn key(text: &str) -> String {
    text.trim().to_lowercase()
}

impl QueryModel {
    /// `unload_after` is 10 minutes in the engine.
    pub fn new(source: Arc<dyn TextModelSource>, unload_after: Duration) -> Self {
        Self::with_retry(source, unload_after, RETRY_AFTER)
    }

    pub(crate) fn with_retry(
        source: Arc<dyn TextModelSource>,
        unload_after: Duration,
        retry_after: Duration,
    ) -> Self {
        let shared = Arc::new(Shared {
            source,
            unload_after,
            retry_after,
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            loaded: AtomicBool::new(false),
            cache: Mutex::new(VecDeque::new()),
        });
        let worker = Arc::clone(&shared);
        // If no thread can be made, every request waits until its caller gives up.
        let thread = std::thread::Builder::new()
            .name("query-model".into())
            .spawn(move || worker.run())
            .ok();
        Self {
            shared,
            thread: Mutex::new(thread),
        }
    }

    /// The vector of a query text. `None` if `cancelled` became true first, or the
    /// model was stopped. A caller that is cancelled returns within about 20 ms,
    /// even while the model is loading.
    pub fn embed(
        &self,
        text: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Arc<Vec<f32>>>, QueryModelError> {
        if let Some(hit) = self.shared.cached(&key(text)) {
            return Ok(Some(hit));
        }
        if !self.shared.source.installed() {
            return Err(QueryModelError::NotInstalled);
        }
        let slot = Arc::new(Slot {
            answer: Mutex::new(None),
            ready: Condvar::new(),
            abandoned: AtomicBool::new(false),
        });
        {
            let mut state = lock(&self.shared.state);
            if state.stop {
                return Ok(None);
            }
            state.queue.push_back(Request {
                text: text.to_string(),
                slot: Arc::clone(&slot),
            });
        }
        self.shared.wake.notify_all();

        let mut answer = lock(&slot.answer);
        loop {
            match answer.take() {
                Some(Answer::Vector(v)) => return Ok(Some(v)),
                Some(Answer::Failed(why)) => return Err(QueryModelError::Failed(why)),
                Some(Answer::Stopped) => return Ok(None),
                None => {}
            }
            if cancelled() {
                slot.abandoned.store(true, Ordering::Relaxed);
                return Ok(None);
            }
            answer = slot
                .ready
                .wait_timeout(answer, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Starts loading the model and returns at once.
    pub fn warm_up(&self) {
        if !self.shared.source.installed() {
            return;
        }
        lock(&self.shared.state).warm = true;
        self.shared.wake.notify_all();
    }

    pub fn is_loaded(&self) -> bool {
        self.shared.loaded.load(Ordering::Relaxed)
    }

    /// Stops the thread. Waits at most for the step it is in now. Callers that are
    /// still waiting get `None`.
    pub fn stop(&self) {
        lock(&self.shared.state).stop = true;
        self.shared.wake.notify_all();
        if let Some(thread) = lock(&self.thread).take() {
            let _ = thread.join();
        }
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        lock(&self.shared.state).queue.len()
    }
}

impl Drop for QueryModel {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn cached(&self, key: &str) -> Option<Arc<Vec<f32>>> {
        let mut cache = lock(&self.cache);
        let at = cache.iter().position(|(k, _)| k == key)?;
        let entry = cache.remove(at)?;
        let vector = Arc::clone(&entry.1);
        cache.push_back(entry);
        Some(vector)
    }

    fn remember(&self, key: String, vector: Arc<Vec<f32>>) {
        let mut cache = lock(&self.cache);
        cache.retain(|(k, _)| *k != key);
        cache.push_back((key, vector));
        while cache.len() > CACHE_SIZE {
            cache.pop_front();
        }
    }

    fn set_loaded(&self, loaded: bool) {
        self.loaded.store(loaded, Ordering::Relaxed);
        if !loaded {
            lock(&self.cache).clear();
        }
    }

    fn run(&self) {
        let mut model: Option<Box<dyn TextModel>> = None;
        let mut unload_at = Instant::now();
        // The last failure: when, and what to tell callers who come before the next try.
        let mut failure: Option<(Instant, String)> = None;
        loop {
            let work = match self.next_work(model.is_some(), unload_at) {
                Work::Stop => break,
                Work::Unload => {
                    model = None;
                    self.set_loaded(false);
                    continue;
                }
                work => work,
            };
            match work {
                Work::Load => {
                    if let Some((when, why)) = &failure
                        && when.elapsed() < self.retry_after
                    {
                        self.fail_all(why);
                        continue;
                    }
                    match self.load() {
                        Ok(loaded) => {
                            model = Some(loaded);
                            failure = None;
                            self.set_loaded(true);
                            unload_at = Instant::now() + self.unload_after;
                        }
                        Err(why) => {
                            self.fail_all(&why);
                            failure = Some((Instant::now(), why));
                        }
                    }
                }
                Work::Embed(request) => {
                    let Some(loaded) = model.as_mut() else {
                        continue;
                    };
                    let text = key(&request.text);
                    let result = catch_unwind(AssertUnwindSafe(|| loaded.embed(&request.text)));
                    match result {
                        Ok(Ok(vector)) => {
                            let vector = Arc::new(vector);
                            self.remember(text, Arc::clone(&vector));
                            request.slot.give(Answer::Vector(vector));
                            unload_at = Instant::now() + self.unload_after;
                        }
                        Ok(Err(why)) => request.slot.give(Answer::Failed(why)),
                        Err(_) => {
                            let why = "the model stopped working".to_string();
                            request.slot.give(Answer::Failed(why.clone()));
                            model = None;
                            self.set_loaded(false);
                            failure = Some((Instant::now(), why));
                        }
                    }
                }
                Work::Stop | Work::Unload => {}
            }
        }
        self.set_loaded(false);
        let mut state = lock(&self.state);
        for request in state.queue.drain(..) {
            request.slot.give(Answer::Stopped);
        }
    }

    fn load(&self) -> Result<Box<dyn TextModel>, String> {
        catch_unwind(AssertUnwindSafe(|| self.source.load()))
            .unwrap_or_else(|_| Err("the model could not be loaded".to_string()))
    }

    fn fail_all(&self, why: &str) {
        let mut state = lock(&self.state);
        state.warm = false;
        for request in state.queue.drain(..) {
            request.slot.give(Answer::Failed(why.to_string()));
        }
    }

    /// Sleeps until there is something to do.
    fn next_work(&self, loaded: bool, unload_at: Instant) -> Work {
        let mut state = lock(&self.state);
        loop {
            if state.stop {
                return Work::Stop;
            }
            // Callers that left are not worth embedding for.
            state
                .queue
                .retain(|r| !r.slot.abandoned.load(Ordering::Relaxed));
            if !loaded && (state.warm || !state.queue.is_empty()) {
                state.warm = false;
                return Work::Load;
            }
            state.warm = false;
            // Newest first: the person has most likely moved on from the older ones.
            if let Some(request) = state.queue.pop_back() {
                if let Some(vector) = self.cached(&key(&request.text)) {
                    request.slot.give(Answer::Vector(vector));
                    continue;
                }
                return Work::Embed(request);
            }
            if !loaded {
                state = self
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let now = Instant::now();
            if now >= unload_at {
                return Work::Unload;
            }
            state = self
                .wake
                .wait_timeout(state, unload_at - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

enum Work {
    Load,
    Embed(Request),
    Unload,
    Stop,
}

/// SigLIP2 B/16 with int8 weights, from the models folder.
pub(crate) struct SiglipTextSource {
    store: spotcast_models::ModelStore,
}

impl SiglipTextSource {
    const DIR: &'static str = "siglip2-b16-224";
    const MODEL: &'static str = "text_model_int8.onnx";
    const TOKENIZER: &'static str = "tokenizer.json";

    pub fn new(store: spotcast_models::ModelStore) -> Self {
        Self { store }
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.store.root().join(Self::DIR).join(name)
    }

    /// A file counts as installed if it and its `.ok` marker exist and it has content.
    /// Sizes and checksums are not checked here. Missing: `ModelStore::installed_text`
    /// from issue 15, which does check the size and the marker. Part B switches to it.
    fn has(&self, name: &str) -> bool {
        let marker = self.path(&format!("{name}.ok"));
        std::fs::metadata(self.path(name)).is_ok_and(|m| m.len() > 0) && marker.is_file()
    }

    /// Half of the available threads, between 1 and 8.
    fn threads() -> usize {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        (cpus / 2).clamp(1, 8)
    }
}

impl TextModelSource for SiglipTextSource {
    fn installed(&self) -> bool {
        self.has(Self::MODEL) && self.has(Self::TOKENIZER)
    }

    fn load(&self) -> Result<Box<dyn TextModel>, String> {
        use spotcast_models::{PhotoModel, Precision, TextEncoder, TextFiles};
        let files = TextFiles {
            model: PhotoModel::Siglip2B16,
            precision: Precision::Int8,
            onnx: self.path(Self::MODEL),
            tokenizer: self.path(Self::TOKENIZER),
        };
        // The error text of the models crate holds file paths, so it is not passed on.
        let encoder =
            TextEncoder::load(&files, Self::threads()).map_err(|_| "cannot load it".to_string())?;
        Ok(Box::new(SiglipText(encoder)))
    }
}

struct SiglipText(spotcast_models::TextEncoder);

impl TextModel for SiglipText {
    fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
        self.0
            .embed(text)
            .map(|e| e.as_slice().to_vec())
            .map_err(|_| "cannot embed the text".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A door that tests open and close.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        changed: Condvar,
    }

    impl Gate {
        fn open(&self) {
            *lock(&self.open) = true;
            self.changed.notify_all();
        }
        fn pass(&self) {
            let mut open = lock(&self.open);
            while !*open {
                open = self.changed.wait(open).unwrap();
            }
        }
    }

    #[derive(Default)]
    struct Fake {
        installed: AtomicBool,
        gate: Gate,
        loads: AtomicUsize,
        /// How many of the next loads fail.
        fail_loads: AtomicUsize,
        /// Texts that panic the model.
        panic_on: Mutex<Option<String>>,
        embedded: Mutex<Vec<String>>,
    }

    impl Fake {
        fn ready() -> Arc<Self> {
            let fake = Arc::new(Self::default());
            fake.installed.store(true, Ordering::Relaxed);
            fake.gate.open();
            fake
        }
        fn closed() -> Arc<Self> {
            let fake = Arc::new(Self::default());
            fake.installed.store(true, Ordering::Relaxed);
            fake
        }
        fn loads(&self) -> usize {
            self.loads.load(Ordering::Relaxed)
        }
        fn embedded(&self) -> Vec<String> {
            lock(&self.embedded).clone()
        }
    }

    struct FakeModel(Arc<Fake>);

    impl TextModelSource for Arc<Fake> {
        fn installed(&self) -> bool {
            self.installed.load(Ordering::Relaxed)
        }
        fn load(&self) -> Result<Box<dyn TextModel>, String> {
            self.gate.pass();
            self.loads.fetch_add(1, Ordering::Relaxed);
            if self.fail_loads.load(Ordering::Relaxed) > 0 {
                self.fail_loads.fetch_sub(1, Ordering::Relaxed);
                return Err("no luck".into());
            }
            Ok(Box::new(FakeModel(Arc::clone(self))))
        }
    }

    impl TextModel for FakeModel {
        fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
            if lock(&self.0.panic_on).as_deref() == Some(text) {
                panic!("the fake model panics");
            }
            lock(&self.0.embedded).push(text.to_string());
            Ok(vec![text.len() as f32, 1.0])
        }
    }

    const LONG: Duration = Duration::from_secs(3600);
    const NEVER: &dyn Fn() -> bool = &|| false;

    fn model(fake: &Arc<Fake>, unload_after: Duration) -> QueryModel {
        QueryModel::with_retry(Arc::new(Arc::clone(fake)), unload_after, Duration::ZERO)
    }

    /// Waits for something other threads do, up to a generous limit.
    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let limit = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < limit, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn answers_and_caches() {
        let fake = Fake::ready();
        let qm = model(&fake, LONG);
        let a = qm.embed("Red Bus", NEVER).unwrap().unwrap();
        assert_eq!(*a, vec![7.0, 1.0]);
        assert!(qm.is_loaded());
        // The same text, differently written, comes from the cache.
        let b = qm.embed("  red bus ", NEVER).unwrap().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(fake.embedded(), ["Red Bus"]);
        assert_eq!(fake.loads(), 1);
    }

    #[test]
    fn not_installed_does_nothing() {
        let fake = Fake::ready();
        fake.installed.store(false, Ordering::Relaxed);
        let qm = model(&fake, LONG);
        assert_eq!(qm.embed("x", NEVER), Err(QueryModelError::NotInstalled));
        qm.warm_up();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(fake.loads(), 0);
        assert!(!qm.is_loaded());
    }

    #[test]
    fn a_cancelled_caller_returns_while_the_model_loads() {
        let fake = Fake::closed();
        let qm = model(&fake, LONG);
        let start = Instant::now();
        let got = qm.embed("dog", &|| start.elapsed() > Duration::from_millis(30));
        assert_eq!(got, Ok(None));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(!qm.is_loaded());
        // The load goes on and the next caller gets the model.
        fake.gate.open();
        assert!(qm.embed("cat", NEVER).unwrap().is_some());
        assert_eq!(fake.loads(), 1);
        // The cancelled caller's text was never embedded.
        assert_eq!(fake.embedded(), ["cat"]);
    }

    #[test]
    fn many_callers_at_once() {
        let fake = Fake::closed();
        let qm = Arc::new(model(&fake, LONG));
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let qm = Arc::clone(&qm);
                std::thread::spawn(move || {
                    let text = "x".repeat(i + 1);
                    let v = qm.embed(&text, NEVER).unwrap().unwrap();
                    assert_eq!(v[0], (i + 1) as f32);
                })
            })
            .collect();
        wait_until("all callers to wait", || qm.waiting() == 16);
        fake.gate.open();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(fake.loads(), 1);
        assert_eq!(fake.embedded().len(), 16);
    }

    #[test]
    fn newest_request_is_answered_first() {
        let fake = Fake::closed();
        let qm = Arc::new(model(&fake, LONG));
        let mut handles = Vec::new();
        for (n, text) in ["first", "second", "third"].into_iter().enumerate() {
            let qm2 = Arc::clone(&qm);
            handles.push(std::thread::spawn(move || qm2.embed(text, NEVER)));
            wait_until("the caller to wait", || qm.waiting() == n + 1);
        }
        fake.gate.open();
        for h in handles {
            assert!(h.join().unwrap().unwrap().is_some());
        }
        assert_eq!(fake.embedded(), ["third", "second", "first"]);
    }

    #[test]
    fn a_caller_that_left_is_skipped() {
        let fake = Fake::closed();
        let qm = Arc::new(model(&fake, LONG));
        let gone = Arc::new(AtomicBool::new(false));
        let (qm1, gone1) = (Arc::clone(&qm), Arc::clone(&gone));
        let first =
            std::thread::spawn(move || qm1.embed("gone", &|| gone1.load(Ordering::Relaxed)));
        wait_until("the first caller", || qm.waiting() == 1);
        let qm2 = Arc::clone(&qm);
        let second = std::thread::spawn(move || qm2.embed("stays", NEVER));
        wait_until("the second caller", || qm.waiting() == 2);
        gone.store(true, Ordering::Relaxed);
        assert_eq!(first.join().unwrap(), Ok(None));
        fake.gate.open();
        assert!(second.join().unwrap().unwrap().is_some());
        assert_eq!(fake.embedded(), ["stays"]);
    }

    #[test]
    fn unloads_when_idle_and_loads_again() {
        let fake = Fake::ready();
        let qm = model(&fake, Duration::from_millis(40));
        qm.embed("one", NEVER).unwrap();
        assert_eq!(fake.loads(), 1);
        wait_until("the unload", || !qm.is_loaded());
        // The cache goes with the model, so the same text is embedded again.
        qm.embed("one", NEVER).unwrap();
        assert_eq!(fake.loads(), 2);
        assert_eq!(fake.embedded(), ["one", "one"]);
    }

    #[test]
    fn warm_up_loads_without_embedding() {
        let fake = Fake::ready();
        let qm = model(&fake, LONG);
        qm.warm_up();
        wait_until("the load", || qm.is_loaded());
        assert_eq!(fake.loads(), 1);
        assert!(fake.embedded().is_empty());
        qm.embed("a", NEVER).unwrap();
        assert_eq!(fake.loads(), 1);
    }

    #[test]
    fn stop_while_loading() {
        let fake = Fake::closed();
        let qm = Arc::new(model(&fake, LONG));
        let qm1 = Arc::clone(&qm);
        let caller = std::thread::spawn(move || qm1.embed("a", NEVER));
        wait_until("the caller", || qm.waiting() == 1);
        // The load can only end after stop was asked for.
        let fake2 = Arc::clone(&fake);
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            fake2.gate.open();
        });
        qm.stop();
        opener.join().unwrap();
        assert_eq!(caller.join().unwrap(), Ok(None));
        // Later callers are not left waiting.
        assert_eq!(qm.embed("b", NEVER), Ok(None));
    }

    #[test]
    fn a_failed_load_is_reported_then_tried_again() {
        let fake = Fake::ready();
        fake.fail_loads.store(1, Ordering::Relaxed);
        let qm = model(&fake, LONG);
        let first = qm.embed("a", NEVER);
        assert!(matches!(first, Err(QueryModelError::Failed(_))));
        assert!(!qm.is_loaded());
        assert!(qm.embed("a", NEVER).unwrap().is_some());
        assert_eq!(fake.loads(), 2);
    }

    #[test]
    fn a_failed_load_is_not_tried_again_too_soon() {
        let fake = Fake::ready();
        fake.fail_loads.store(1, Ordering::Relaxed);
        let qm = QueryModel::with_retry(Arc::new(Arc::clone(&fake)), LONG, LONG);
        assert!(qm.embed("a", NEVER).is_err());
        assert!(qm.embed("b", NEVER).is_err());
        qm.warm_up();
        assert_eq!(fake.loads(), 1);
    }

    #[test]
    fn a_panic_is_a_failure_and_unloads() {
        let fake = Fake::ready();
        *lock(&fake.panic_on) = Some("boom".into());
        let qm = model(&fake, LONG);
        assert!(qm.embed("fine", NEVER).unwrap().is_some());
        assert!(matches!(
            qm.embed("boom", NEVER),
            Err(QueryModelError::Failed(_))
        ));
        assert!(!qm.is_loaded());
        assert!(qm.embed("fine again", NEVER).unwrap().is_some());
        assert_eq!(fake.loads(), 2);
    }

    #[test]
    fn cache_keeps_the_newest_64() {
        let fake = Fake::ready();
        let qm = model(&fake, LONG);
        for i in 0..70 {
            qm.embed(&format!("q{i}"), NEVER).unwrap();
        }
        assert_eq!(fake.embedded().len(), 70);
        qm.embed("q69", NEVER).unwrap();
        qm.embed("q10", NEVER).unwrap();
        assert_eq!(fake.embedded().len(), 70);
        qm.embed("q0", NEVER).unwrap();
        assert_eq!(fake.embedded().len(), 71);
    }

    /// Measures how late a cancelled caller returns while the model loads for 1.2 s.
    #[test]
    #[ignore = "a measurement: run with --release -- --ignored --nocapture"]
    fn cancel_delay_during_a_slow_load() {
        struct Slow;
        impl TextModelSource for Slow {
            fn installed(&self) -> bool {
                true
            }
            fn load(&self) -> Result<Box<dyn TextModel>, String> {
                std::thread::sleep(Duration::from_millis(1200));
                Err("only a timing test".into())
            }
        }
        let qm = QueryModel::with_retry(Arc::new(Slow), LONG, Duration::ZERO);
        let mut delays = Vec::new();
        for _ in 0..20 {
            let stop_at =
                Instant::now() + Duration::from_millis(100 + (delays.len() as u64 * 7) % 10);
            let got = qm.embed("x", &|| Instant::now() >= stop_at);
            delays.push(Instant::now().saturating_duration_since(stop_at));
            assert_eq!(got, Ok(None));
            // Let the 1.2 s load end before the next round.
            wait_until("the load to end", || {
                lock(&qm.shared.state).queue.is_empty()
            });
            std::thread::sleep(Duration::from_millis(1300));
        }
        delays.sort();
        println!(
            "cancel delay: min {:?}, median {:?}, max {:?}",
            delays[0], delays[10], delays[19]
        );
    }
}
