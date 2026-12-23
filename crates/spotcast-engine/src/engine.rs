//! Starting and stopping the engine.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use spotcast_core::check;
use spotcast_core::documents;
use spotcast_core::embed as core_embed;
use spotcast_core::image_text as core_image_text;
use spotcast_core::names::NameIndex;
use spotcast_core::photos as core_photos;
use spotcast_core::queue::JobHandler;
use spotcast_core::queue::Stopping;
use spotcast_core::scan::{ScanOutcome, ScanReport, Scanner};
use spotcast_core::text::TextHandler;
use spotcast_core::user_settings;
use spotcast_core::watch::{
    BackendFactory, EventSink, FolderWatcher, WatchBackend, WatchFailure, WatchOptions,
    system_backend,
};
use spotcast_core::{ChangeSink, Database, PowerSource, Queue, SystemClock, Worker};
use spotcast_platform::instance;
use spotcast_platform::ipc::{Listener, ListenerCloser, Stream};
use spotcast_platform::private::{private_dir, private_file};
use spotcast_proto::{Reply, ReplyBody, encode_line, error_code};

use crate::apps::{AppSource, Catalog, system_apps};
use crate::image_text::{ImageTextHandler, OcrSource, SharedReader, TextReaderSource};
use crate::passage_embed::{EmbedHandler, PassageModelSource};
use crate::passage_index::PassageIndex;
use crate::passage_model::{MiniLmQuerySource, MiniLmSource};
use crate::pdf::{Child, LibrarySource, PdfHandler, StoreLibrary};
use crate::photo_index::{PhotoIndex, Sinks};
use crate::photos::{self, ImageModelSource, PhotoHandler, SiglipSource};
use crate::query_model::{QueryModel, SiglipTextSource};
use crate::ranking::Usages;
use crate::scanned_pdf::ScannedPdfHandler;
use crate::settings_api;
use crate::shared::{Admission, Registry, Shared, ShutdownHandle, lock};
use crate::{Config, StartError, conn};

/// Present in the data folder while an engine runs. Found at start, it says that the last
/// run did not end cleanly, so the database is checked.
const RUNNING_MARKER: &str = "engine.running";
const STOP_WAIT: Duration = Duration::from_secs(3);
/// The text model is freed this long after the last search.
pub const QUERY_MODEL_UNLOAD_AFTER: Duration = Duration::from_secs(10 * 60);

/// What the engine is started with besides its folders: the models and programs it uses.
/// Tests give fakes. The constructors `start`, `start_with_backend`, and so on fill it in.
pub struct Sources {
    pub photo_models: Arc<dyn ImageModelSource>,
    pub query_model: Arc<QueryModel>,
    pub apps: AppSource,
    /// Builds the handler for text jobs. Tests use a slow one.
    pub text: Box<dyn FnOnce(Arc<Database>) -> Arc<dyn JobHandler>>,
    /// The program that reads PDFs.
    pub pdf_child: Child,
    pub passage_models: Arc<dyn PassageModelSource>,
    /// The text model that embeds a search query, for meaning search.
    pub meaning_model: Arc<QueryModel>,
    /// The reader of text in pictures. Until one is installed, its jobs wait.
    pub text_reader: Arc<dyn TextReaderSource>,
}

/// A running engine. Dropping it stops it.
pub struct Engine {
    shared: Arc<Shared>,
    socket_path: std::path::PathBuf,
    accept: Option<JoinHandle<()>>,
    closer: Option<ListenerCloser>,
    worker: Option<Worker>,
    /// Removed by a clean stop.
    marker: std::path::PathBuf,
    /// Held to keep the lock until the engine is gone.
    lock_file: Option<std::fs::File>,
    stop_jobs: Stopping,
}

struct SystemPower;

impl PowerSource for SystemPower {
    /// A system that cannot say counts as not on battery.
    fn on_battery(&self) -> bool {
        spotcast_platform::power::on_battery().unwrap_or(false)
    }
}

impl Engine {
    /// Starts the engine and returns when it answers on the socket.
    pub fn start(config: Config, shutdown: ShutdownHandle) -> Result<Self, StartError> {
        Self::start_with_backend(config, shutdown, Box::new(system_backend), system_apps())
    }

    /// Like `start`, with another folder watching backend and another application list.
    /// Tests use them to make the system's backend fail and to keep the system's
    /// applications out of the results.
    pub fn start_with_backend(
        config: Config,
        shutdown: ShutdownHandle,
        backend: BackendFactory,
        apps: AppSource,
    ) -> Result<Self, StartError> {
        let models = Arc::new(SiglipSource::new(config.models_dir.clone()));
        Self::start_with_models(config, shutdown, backend, models, apps)
    }

    /// Like `start_with_backend`, with another photo model source. Tests use a fake.
    /// The text model is the real one, from `config.models_dir`.
    pub fn start_with_models(
        config: Config,
        shutdown: ShutdownHandle,
        backend: BackendFactory,
        models: Arc<dyn ImageModelSource>,
        apps: AppSource,
    ) -> Result<Self, StartError> {
        let text = Arc::new(SiglipTextSource::new(config.models_dir.clone()));
        let query_model = Arc::new(QueryModel::new(text, QUERY_MODEL_UNLOAD_AFTER));
        Self::start_with_sources(config, shutdown, backend, models, query_model, apps)
    }

    /// Like `start_with_models`, with the text model for queries too.
    pub fn start_with_sources(
        config: Config,
        shutdown: ShutdownHandle,
        backend: BackendFactory,
        models: Arc<dyn ImageModelSource>,
        query_model: Arc<QueryModel>,
        apps: AppSource,
    ) -> Result<Self, StartError> {
        Self::start_with_text(config, shutdown, backend, models, query_model, apps, |db| {
            Arc::new(TextHandler::new(db))
        })
    }

    /// Like `start_with_sources`, with another handler for text jobs. Tests use a slow one.
    pub fn start_with_text(
        config: Config,
        shutdown: ShutdownHandle,
        backend: BackendFactory,
        models: Arc<dyn ImageModelSource>,
        query_model: Arc<QueryModel>,
        apps: AppSource,
        text: impl FnOnce(Arc<Database>) -> Arc<dyn JobHandler> + 'static,
    ) -> Result<Self, StartError> {
        Self::start_with_pdf(
            config,
            shutdown,
            backend,
            models,
            query_model,
            apps,
            text,
            Child::current(),
        )
    }

    /// Like `start_with_text`, with the program that reads PDFs as another one. Tests use
    /// `spotcastd` itself, or a script that stands in for it.
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_pdf(
        config: Config,
        shutdown: ShutdownHandle,
        backend: BackendFactory,
        models: Arc<dyn ImageModelSource>,
        query_model: Arc<QueryModel>,
        apps: AppSource,
        text: impl FnOnce(Arc<Database>) -> Arc<dyn JobHandler> + 'static,
        pdf_child: Child,
    ) -> Result<Self, StartError> {
        let sources = Sources {
            photo_models: models,
            query_model,
            apps,
            text: Box::new(text),
            pdf_child,
            passage_models: Arc::new(MiniLmSource::new(config.models_dir.clone())),
            meaning_model: Arc::new(QueryModel::new(
                Arc::new(MiniLmQuerySource::new(config.models_dir.clone())),
                QUERY_MODEL_UNLOAD_AFTER,
            )),
            text_reader: Arc::new(OcrSource::new(config.models_dir.clone())),
        };
        Self::start_with(config, shutdown, backend, sources)
    }

    /// The full start: every source is given. The other constructors fill in `Sources`.
    pub fn start_with(
        config: Config,
        shutdown: ShutdownHandle,
        backend: BackendFactory,
        sources: Sources,
    ) -> Result<Self, StartError> {
        let Sources {
            photo_models: models,
            query_model,
            apps,
            text,
            pdf_child,
            passage_models,
            meaning_model,
            text_reader,
        } = sources;
        private_dir(&config.data_dir)?;
        let lock_file = instance::take_lock(&config.data_dir.join("engine.lock"))?;
        prepare_socket_dir(&config)?;
        instance::clear_stale_socket(&config.socket_path, "engine", "SPOTCAST_SOCKET")?;

        let marker = config.data_dir.join(RUNNING_MARKER);
        let unclean = marker.try_exists()?;
        drop(private_file(&marker)?);
        let passage_key = passage_models.key().to_string();
        let Index {
            db,
            names,
            usages,
            user,
            rebuilt,
            folders_lost,
        } = open_index(&config.data_dir, unclean, &passage_key, text_reader.key())?;
        let text = text(db.clone());
        let photo_index = Arc::new(PhotoIndex::new(photos::MODEL_KEY));
        let passage_index = Arc::new(PassageIndex::new(&passage_key));
        let sink: Arc<dyn ChangeSink> = Arc::new(Sinks(vec![
            names.clone() as Arc<dyn ChangeSink>,
            photo_index.clone() as Arc<dyn ChangeSink>,
            passage_index.clone() as Arc<dyn ChangeSink>,
        ]));
        let scanner = Arc::new(Scanner::new(db.clone(), sink.clone()));
        scanner.set_excluded(settings_api::excluded_paths(&user));
        // Set at stop, so that slow work gives up and the stop stays quick.
        let stop_jobs = Stopping::default();
        let photo_handler = PhotoHandler::new(db.clone(), models.clone(), photos::UNLOAD_AFTER)
            .with_stop(stop_jobs.clone());
        let pdf_library: Arc<dyn LibrarySource> =
            Arc::new(StoreLibrary::new(config.models_dir.clone()));
        let pdf_handler = PdfHandler::new(db.clone(), pdf_library.clone(), pdf_child.clone())
            .with_stop(stop_jobs.clone());
        let embed_handler = EmbedHandler::new(
            db.clone(),
            passage_models.clone(),
            crate::passage_embed::UNLOAD_AFTER,
        )
        .with_stop(stop_jobs.clone());
        // One reader for pictures and scanned pages, so there is one copy in memory.
        let ocr = Arc::new(SharedReader::new(
            text_reader.clone(),
            crate::image_text::UNLOAD_AFTER,
        ));
        let image_text_handler = ImageTextHandler::new(db.clone(), ocr.clone());
        let scanned_handler =
            ScannedPdfHandler::new(db.clone(), pdf_library.clone(), ocr.clone(), pdf_child)
                .with_stop(stop_jobs.clone());
        let queue = Arc::new(Queue::new(
            db.clone(),
            vec![
                text,
                Arc::new(photo_handler),
                Arc::new(pdf_handler),
                Arc::new(embed_handler),
                Arc::new(image_text_handler),
                Arc::new(scanned_handler),
            ],
            Arc::new(SystemPower),
            Arc::new(SystemClock),
        )?);
        queue.keep_jobs_of_missing_files();
        queue.set_gates(settings_api::disabled_kinds(&user), user.battery);
        let worker = queue.start()?;
        let on_scan = scan_callback(&queue);
        let (watcher, watch_problem) = start_watcher(&db, &scanner, &on_scan, backend);
        let shared = Arc::new(Shared {
            db,
            names,
            photo_index,
            passage_index,
            passage_models,
            meaning_model,
            text_reader,
            meaning_search_failed: false.into(),
            sink,
            scanner,
            queue,
            photo_models: models,
            pdf_library,
            query_model,
            photo_search_failed: false.into(),
            watcher: Mutex::new(watcher),
            watch_problem,
            on_scan,
            shutdown,
            stopping: false.into(),
            registry: Registry::default(),
            home_dir: config.home_dir.clone(),
            apps: Catalog::new(apps),
            usages,
            settings: Mutex::new(user),
            index_rebuilt: rebuilt,
            folders_lost,
        });
        // The list is read in the background, so that starting does not wait for it.
        shared.apps.reload_in_background();
        let listener = match Listener::bind(&config.socket_path) {
            Ok(listener) => listener,
            Err(e) => {
                let mut engine =
                    Engine::unbound(shared, &config, worker, lock_file, marker, stop_jobs);
                engine.stop_inner();
                return Err(e.into());
            }
        };
        let closer = match listener.closer() {
            Ok(closer) => closer,
            Err(e) => {
                let mut engine =
                    Engine::unbound(shared, &config, worker, lock_file, marker, stop_jobs);
                engine.stop_inner();
                return Err(e.into());
            }
        };
        let accept = spawn_accept(shared.clone(), listener)?;
        eprintln!("spotcastd: started");
        Ok(Engine {
            marker,
            stop_jobs,
            shared,
            socket_path: config.socket_path,
            accept: Some(accept),
            closer: Some(closer),
            worker: Some(worker),
            lock_file: Some(lock_file),
        })
    }

    fn unbound(
        shared: Arc<Shared>,
        config: &Config,
        worker: Worker,
        lock_file: std::fs::File,
        marker: std::path::PathBuf,
        stop_jobs: Stopping,
    ) -> Self {
        Engine {
            marker,
            stop_jobs,
            shared,
            socket_path: config.socket_path.clone(),
            accept: None,
            closer: None,
            worker: Some(worker),
            lock_file: Some(lock_file),
        }
    }

    pub fn shutdown_handle(&self) -> ShutdownHandle {
        self.shared.shutdown.clone()
    }

    /// Stops accepting, stops the watcher and the queue, and removes the socket.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if self.lock_file.is_none() {
            return;
        }
        self.shared.stopping.store(true, Ordering::Release);
        // Ends the blocked accept, or the next one if the thread has not got there yet.
        if let Some(closer) = self.closer.take() {
            let _ = closer.close();
        }
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        self.shared.registry.close_all();
        self.shared.registry.wait_idle(STOP_WAIT);
        self.shared.query_model.stop();
        self.shared.meaning_model.stop();
        // The watcher cancels a running scan when it is dropped.
        drop(lock(&self.shared.watcher).take());
        if let Some(worker) = self.worker.take() {
            self.stop_jobs.set();
            worker.stop();
        }
        if spotcast_platform::ipc::is_socket(&self.socket_path) {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        // Damage seen in this run keeps the marker, so the next start checks and repairs.
        if !check::damage_seen() {
            let _ = std::fs::remove_file(&self.marker);
        }
        self.lock_file = None;
        eprintln!("spotcastd: stopped");
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn prepare_socket_dir(config: &Config) -> Result<(), StartError> {
    let Some(parent) = config.socket_path.parent() else {
        return Ok(());
    };
    if config.private_socket_dir {
        private_dir(parent)?;
    } else {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// The database and what start reads from it.
struct Index {
    db: Arc<Database>,
    names: Arc<NameIndex>,
    usages: Usages,
    user: user_settings::UserSettings,
    /// The database was damaged and has been made again.
    rebuilt: bool,
    /// The old database did not give up all of the chosen folders.
    folders_lost: bool,
}

/// Opens the database, checks it after an unclean end, and reads what start needs. Damage
/// found at any of these steps makes the database again, once.
fn open_index(
    data_dir: &Path,
    unclean: bool,
    passage_key: &str,
    reader_key: &str,
) -> Result<Index, StartError> {
    let path = data_dir.join("spotcast.db");
    // Before the file is created below, in case a repair was stopped half way.
    let swapped = check::finish_swap(&path)?;
    // Created here so that it is private from the start.
    drop(private_file(&path)?);
    let refused = |e| match e {
        spotcast_core::Error::NotSpotcast => StartError::Other(format!(
            "{} is not a Spotcast database, or its first part is destroyed. It was left as \
             it is. Move it away and start Spotcast again, then add your folders again.",
            path.display()
        )),
        e => StartError::from(e),
    };
    let opened = check::open(&path, unclean).map_err(refused)?;
    let mut rebuilt = swapped || opened.rebuilt;
    let mut folders_lost = opened.folders_lost;
    let index = match load(opened.db, passage_key, reader_key) {
        Err(e) if check::is_damage(&e) => {
            let again = check::rebuild(&path).map_err(refused)?;
            rebuilt = true;
            folders_lost |= again.folders_lost;
            load(again.db, passage_key, reader_key)
        }
        other => other,
    };
    let mut index = index.map_err(refused)?;
    drop(private_file(&path)?);
    // Whatever was reported so far has been repaired.
    check::forget_damage();
    index.rebuilt = rebuilt;
    index.folders_lost = match check::drop_damaged_copy(&index.db, &path, rebuilt) {
        Ok(kept) => kept,
        // Tried again at the next start.
        Err(_) => {
            eprintln!("spotcastd: the damaged copy of the database could not be removed");
            folders_lost
        }
    };
    Ok(index)
}

fn load(db: Database, passage_key: &str, reader_key: &str) -> spotcast_core::Result<Index> {
    let db = Arc::new(db);
    db.write(|tx| {
        documents::enqueue_missing(tx)?;
        core_photos::enqueue_missing(tx, photos::MODEL_KEY)?;
        core_embed::enqueue_missing(tx, passage_key)?;
        core_image_text::enqueue_missing(tx, reader_key, None)?;
        spotcast_core::scanned::enqueue_missing(tx, reader_key, None)?;
        Ok(())
    })?;
    // The name index is loaded before the first scan, so that the scan misses nothing.
    let names = Arc::new(NameIndex::load(&db.reader()?)?);
    let usages = Usages::load(&db.reader()?)?;
    let user = user_settings::load(&db.reader()?)?;
    Ok(Index {
        db,
        names,
        usages,
        user,
        rebuilt: false,
        folders_lost: false,
    })
}

/// Wakes the queue after a scan that may have queued work. Short, because the watcher
/// calls it on its own thread.
fn scan_callback(queue: &Arc<Queue>) -> Arc<dyn Fn(&ScanReport) + Send + Sync> {
    let queue = queue.clone();
    Arc::new(move |report: &ScanReport| {
        match report.outcome {
            ScanOutcome::Unavailable => eprintln!("spotcastd: a folder cannot be read"),
            ScanOutcome::Emptied => eprintln!("spotcastd: a folder reads as empty"),
            ScanOutcome::Completed | ScanOutcome::Cancelled => {}
        }
        queue.wake();
    })
}

/// A backend that watches nothing. Scans at start, after folder changes, on request and
/// now and then still work, so files are found, only later.
struct NoWatches;

impl WatchBackend for NoWatches {
    fn per_folder(&self) -> bool {
        false
    }

    fn watch(&mut self, _path: &Path) -> std::result::Result<(), WatchFailure> {
        Err(WatchFailure::Other("watching is off".to_string()))
    }

    fn unwatch(&mut self, _path: &Path) {}
}

fn no_watches(_sink: EventSink) -> spotcast_core::Result<Box<dyn WatchBackend>> {
    Ok(Box::new(NoWatches))
}

/// Starts the watcher. If the system's watching cannot start, for example because the
/// user has used up the system's watch instances, falls back to a watcher without
/// watches, and says so in the problem it returns.
fn start_watcher(
    db: &Arc<Database>,
    scanner: &Arc<Scanner>,
    on_scan: &Arc<dyn Fn(&ScanReport) + Send + Sync>,
    backend: BackendFactory,
) -> (Option<FolderWatcher>, Option<String>) {
    let start = |backend: BackendFactory| {
        FolderWatcher::start_with(
            db.clone(),
            scanner.clone(),
            on_scan.clone(),
            WatchOptions::default(),
            backend,
        )
    };
    if let Ok(watcher) = start(backend) {
        return (Some(watcher), None);
    }
    eprintln!("spotcastd: the system's file watching could not start");
    let problem = "Changes to files are only found by the scan that runs every 30 minutes, \
                   because the system's file watching could not start. Run `spotcast rescan` \
                   to look now.";
    match start(Box::new(no_watches)) {
        Ok(watcher) => (Some(watcher), Some(problem.to_string())),
        Err(_) => {
            eprintln!("spotcastd: the folder watcher could not start");
            (
                None,
                Some(
                    "Files are not scanned, because the folder watcher could not start. \
                     Restart Spotcast to try again."
                        .to_string(),
                ),
            )
        }
    }
}

fn spawn_accept(shared: Arc<Shared>, listener: Listener) -> Result<JoinHandle<()>, StartError> {
    std::thread::Builder::new()
        .name("spotcast-accept".into())
        .spawn(move || accept_loop(&shared, &listener))
        .map_err(Into::into)
}

/// Waits in a blocking `accept`. Stopping shuts the listening socket down, which makes
/// `accept` return an error, whether or not the socket file still exists.
fn accept_loop(shared: &Arc<Shared>, listener: &Listener) {
    loop {
        match listener.accept() {
            Ok(stream) => {
                if shared.is_stopping() {
                    return;
                }
                admit(shared, stream);
            }
            Err(_) if shared.is_stopping() => return,
            Err(_) => {
                eprintln!("spotcastd: accepting a connection failed");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn admit(shared: &Arc<Shared>, stream: Stream) {
    let Some(id) = shared.registry.admit(&stream) else {
        refuse(stream);
        return;
    };
    let admission = Admission {
        shared: shared.clone(),
        id,
    };
    // If the thread cannot start, the admission is dropped with the closure.
    let _ = std::thread::Builder::new()
        .name("spotcast-conn".into())
        .spawn(move || conn::serve(admission, stream));
}

/// Too many connections: say so, and close.
fn refuse(mut stream: Stream) {
    use std::io::Write;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let line = encode_line(&Reply {
        id: 0,
        body: ReplyBody::Error {
            code: error_code::BUSY.to_string(),
            message: "too many connections".to_string(),
        },
    });
    let _ = stream.write_all(&line);
    let _ = stream.close();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::sync::atomic::Ordering;

    use spotcast_proto::{Body, Request, parse_reply};

    fn call(stream: &mut Stream, reader: &mut BufReader<Stream>, id: u64, body: Body) -> ReplyBody {
        use std::io::Write;
        stream
            .write_all(&encode_line(&Request { id, body }))
            .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let reply = parse_reply(line.as_bytes()).unwrap();
        assert_eq!(reply.id, id);
        reply.body
    }

    #[test]
    fn a_panic_in_a_request_gives_an_internal_error_and_the_connection_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("e.sock");
        let engine = Engine::start(
            Config {
                data_dir: dir.path().join("data"),
                socket_path: socket.clone(),
                private_socket_dir: false,
                models_dir: Some(dir.path().join("models")),
                home_dir: None,
            },
            ShutdownHandle::new(),
        )
        .unwrap();
        let mut stream = Stream::connect(&socket).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());

        crate::requests::PANIC_NEXT.store(true, Ordering::SeqCst);
        let reply = call(&mut stream, &mut reader, 1, Body::Status);
        let ReplyBody::Error { code, .. } = reply else {
            panic!("expected an error, got {reply:?}");
        };
        assert_eq!(code, error_code::INTERNAL);
        assert!(matches!(
            call(&mut stream, &mut reader, 2, Body::Status),
            ReplyBody::Status(_)
        ));
        // Searches still work too.
        let search = Body::Search {
            query: "x".into(),
            limit: 5,
            photos: true,
            apps: false,
        };
        assert!(matches!(
            call(&mut stream, &mut reader, 3, search),
            ReplyBody::Results { .. }
        ));
        engine.stop();
    }
}
