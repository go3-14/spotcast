//! The helper engine: this test program started again with an environment variable, running
//! the real engine with fake models. The PDF reader is the real `spotcastd` as a child.

use std::fs::{self, File};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Child as Process, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use spotcast_core::Result as CoreResult;
use spotcast_core::passages::TokenCounter;
use spotcast_core::text::TextHandler;
use spotcast_core::watch::system_backend;
use spotcast_engine::image_text::{TextReader, TextReaderSource};
use spotcast_engine::passage_embed::{PassageModel, PassageModelSource};
use spotcast_engine::pdf::{Child, Limits};
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, TextModel, TextModelSource};
use spotcast_engine::{Config, Engine, ShutdownHandle, Sources};
use spotcast_models::ModelStore;
use spotcast_models::image::RgbImage;
use spotcast_proto::Body;

use crate::common::Client;

const DATA_VAR: &str = "SPOTCAST_CRASH_HELPER_DATA";
/// Milliseconds each fake model call takes, so that kills land in the middle of work.
const DELAY_VAR: &str = "SPOTCAST_CRASH_HELPER_DELAY";
const WAIT: Duration = Duration::from_secs(90);

/// The models folder, if the real PDF library is in it. It is only read.
pub fn pdf_library() -> Option<PathBuf> {
    let dir = std::env::var_os("SPOTCAST_MODELS_DIR").filter(|v| !v.is_empty())?;
    ModelStore::at(&dir).installed_pdfium()?;
    Some(PathBuf::from(dir))
}

fn delay() {
    let ms = super::env_number(DELAY_VAR).unwrap_or(0);
    std::thread::sleep(Duration::from_millis(ms));
}

fn fingerprint(bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// A vector that depends on the input alone.
fn vector(h: u64) -> Vec<f32> {
    let part = |shift: u32| f32::from((h >> shift) as u8) + 1.0;
    let v = [part(0), part(8), part(16), part(24)];
    let length = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter().map(|x| x / length).collect()
}

struct Photos;
struct Photo;

impl ImageModel for Photo {
    fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String> {
        delay();
        Ok(inputs
            .iter()
            .map(|i| {
                vector(fingerprint(
                    i.iter().step_by(97).flat_map(|x| x.to_le_bytes()),
                ))
            })
            .collect())
    }
}

impl ImageModelSource for Photos {
    fn installed(&self) -> bool {
        true
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        Ok(Box::new(Photo))
    }
}

/// Words are tokens.
struct Words;

impl TokenCounter for Words {
    fn token_spans(&self, text: &str) -> CoreResult<Vec<Range<usize>>> {
        let at = |word: &str| word.as_ptr() as usize - text.as_ptr() as usize;
        Ok(text
            .split_whitespace()
            .map(|w| at(w)..at(w) + w.len())
            .collect())
    }

    fn overhead(&self) -> usize {
        2
    }
}

struct Passages;
struct Passage;

impl PassageModel for Passage {
    fn counter(&self) -> &dyn TokenCounter {
        &Words
    }

    fn exact_tokens(&self, text: &str) -> Result<usize, String> {
        Ok(text.split_whitespace().count())
    }

    fn prefix_tokens(&self) -> usize {
        2
    }

    fn embed(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        delay();
        Ok(passages
            .iter()
            .map(|p| vector(fingerprint(p.bytes())))
            .collect())
    }
}

impl PassageModelSource for Passages {
    fn key(&self) -> &str {
        "fake-text/v1"
    }

    fn installed(&self) -> bool {
        true
    }

    fn load(&self) -> Result<Box<dyn PassageModel>, String> {
        Ok(Box::new(Passage))
    }
}

struct Query;
struct QueryText;

impl TextModel for QueryText {
    fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
        Ok(vector(fingerprint(text.bytes())))
    }
}

impl TextModelSource for Query {
    fn installed(&self) -> bool {
        true
    }

    fn load(&self) -> Result<Box<dyn TextModel>, String> {
        Ok(Box::new(QueryText))
    }
}

struct Readers;
struct Reader;

impl TextReader for Reader {
    fn read(&mut self, img: &RgbImage) -> Result<String, String> {
        delay();
        let h = fingerprint(img.as_raw().iter().step_by(101).copied());
        Ok(format!(
            "picture words {} and more",
            ["amber", "basalt", "cedar", "delta"][(h % 4) as usize]
        ))
    }
}

impl TextReaderSource for Readers {
    fn key(&self) -> &str {
        "fake-reader/v1"
    }

    fn installed(&self) -> bool {
        true
    }

    fn load(&self) -> Result<Box<dyn TextReader>, String> {
        Ok(Box::new(Reader))
    }
}

/// Runs the engine if this process was started as the helper, and never returns then.
pub fn run_if_helper() {
    let Some(data) = std::env::var_os(DATA_VAR).map(PathBuf::from) else {
        return;
    };
    let shutdown = ShutdownHandle::new();
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGTERM]).unwrap();
    let asked = shutdown.clone();
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            asked.trigger();
        }
    });
    let models = pdf_library().unwrap_or_else(|| data.join("no-models"));
    let quiet = Duration::from_secs(600);
    let engine = Engine::start_with(
        Config {
            socket_path: data.join("run").join("engine.sock"),
            data_dir: data,
            private_socket_dir: true,
            models_dir: Some(models),
            home_dir: None,
        },
        shutdown.clone(),
        Box::new(system_backend),
        Sources {
            photo_models: Arc::new(Photos),
            query_model: Arc::new(QueryModel::new(Arc::new(Query), quiet)),
            apps: spotcast_engine::apps::fixed_apps(Vec::new()),
            text: Box::new(|db| Arc::new(TextHandler::new(db))),
            pdf_child: Child {
                exe: Some(PathBuf::from(env!("CARGO_BIN_EXE_spotcastd"))),
                limits: Limits::default(),
            },
            passage_models: Arc::new(Passages),
            meaning_model: Arc::new(QueryModel::new(Arc::new(Query), quiet)),
            text_reader: Arc::new(Readers),
        },
    );
    match engine {
        Ok(engine) => {
            shutdown.wait();
            engine.stop();
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("helper: the engine did not start: {e}");
            std::process::exit(1);
        }
    }
}

/// A data folder for one helper engine at a time.
pub struct Data {
    pub dir: PathBuf,
    pub delay_ms: u64,
}

impl Data {
    pub fn socket(&self) -> PathBuf {
        self.dir.join("run").join("engine.sock")
    }

    pub fn db(&self) -> PathBuf {
        self.dir.join("spotcast.db")
    }

    pub fn log(&self) -> PathBuf {
        self.dir.with_extension("log")
    }

    pub fn spawn(&self) -> Helper {
        fs::create_dir_all(&self.dir).unwrap();
        let log = File::options()
            .create(true)
            .append(true)
            .open(self.log())
            .unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "helper_process",
                "--exact",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(DATA_VAR, &self.dir)
            .env(DELAY_VAR, self.delay_ms.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        Helper { child }
    }

    /// Nothing panicked in any run so far.
    pub fn assert_no_panic(&self) {
        let log = fs::read_to_string(self.log()).unwrap_or_default();
        assert!(!log.contains("panicked"), "a helper panicked:\n{log}");
    }
}

pub struct Helper {
    pub child: Process,
}

impl Helper {
    pub fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn term(&self) {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }

    pub fn wait_exit(&mut self) -> bool {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.success();
            }
            assert!(start.elapsed() < WAIT, "the engine did not exit");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Connects once the engine answers. None if the process ends first.
    pub fn client(&mut self, socket: &Path) -> Option<Client> {
        let start = Instant::now();
        loop {
            if let Some(client) = Client::try_connect(socket) {
                return Some(client);
            }
            if !self.running() {
                return None;
            }
            assert!(start.elapsed() < WAIT, "the engine does not answer");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Stops it as a user would, and checks that it ended well.
    pub fn stop(&mut self) {
        self.term();
        assert!(self.wait_exit(), "the engine did not stop cleanly");
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Adds the folder and switches text in its pictures on, whatever was done before.
pub fn choose_folder(client: &mut Client, docs: &Path) {
    if client.status().folders == 0 {
        client.add_folder(docs);
    }
    client.ok(Body::SetFolder {
        path: docs.to_str().unwrap().to_string(),
        read_images: true,
    });
}

/// Waits until the folder has been scanned as it now is, and no job is left to run.
pub fn index_all(data: &Data, client: &mut Client, docs: &Path) {
    client.ok(Body::Rescan {
        accept_empty: Some(docs.to_str().unwrap().to_string()),
    });
    let db = rusqlite::Connection::open(data.db()).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let start = Instant::now();
    let mut quiet_since = None;
    loop {
        let busy: i64 = db
            .query_row(
                "SELECT count(*) FROM jobs WHERE state <> 'failed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if busy > 0 || client.status().scanning {
            quiet_since = None;
        } else if quiet_since.get_or_insert_with(Instant::now).elapsed()
            > Duration::from_millis(400)
        {
            return;
        }
        assert!(
            start.elapsed() < WAIT,
            "jobs are still not done: {:?}, scanning {}",
            waiting_jobs(&db),
            client.status().scanning
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// What a run that does not finish is stuck on. No file names.
fn waiting_jobs(db: &rusqlite::Connection) -> Vec<String> {
    let mut stmt = db
        .prepare(
            "SELECT kind || ' ' || state || ' attempts ' || attempts || ' due in ' || \
             (not_before - unixepoch()) || ' ' || coalesce(last_error, '-') \
             FROM jobs WHERE state <> 'failed' LIMIT 8",
        )
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
