//! Starting and stopping the engine.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use spotcast_core::names::NameIndex;
use spotcast_core::scan::{ScanOutcome, ScanReport, Scanner};
use spotcast_core::text::TextHandler;
use spotcast_core::watch::{FolderWatcher, WatchOptions};
use spotcast_core::{ChangeSink, Database, PowerSource, Queue, SystemClock, Worker};
use spotcast_platform::ipc::{Listener, Stream};
use spotcast_platform::private::{private_dir, private_file};
use spotcast_proto::{Reply, ReplyBody, encode_line, error_code};

use crate::shared::{Admission, Registry, Shared, ShutdownHandle, lock};
use crate::{Config, StartError, conn, instance};

const STOP_WAIT: Duration = Duration::from_secs(3);

/// A running engine. Dropping it stops it.
pub struct Engine {
    shared: Arc<Shared>,
    socket_path: std::path::PathBuf,
    accept: Option<JoinHandle<()>>,
    worker: Option<Worker>,
    /// Held to keep the lock until the engine is gone.
    lock_file: Option<std::fs::File>,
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
        private_dir(&config.data_dir)?;
        let lock_file = instance::take_lock(&config.data_dir.join("engine.lock"))?;
        prepare_socket_dir(&config)?;
        instance::clear_stale_socket(&config.socket_path)?;

        let db = open_database(&config.data_dir)?;
        // The name index is loaded before the first scan, so that the scan misses nothing.
        let names = Arc::new(NameIndex::load(&db.reader()?)?);
        let scanner = Arc::new(Scanner::new(
            db.clone(),
            names.clone() as Arc<dyn ChangeSink>,
        ));
        let queue = Arc::new(Queue::new(
            db.clone(),
            vec![Arc::new(TextHandler)],
            Arc::new(SystemPower),
            Arc::new(SystemClock),
        )?);
        let worker = queue.start()?;
        let on_scan = scan_callback(&queue);
        let (watcher, watch_problem) = match FolderWatcher::start(
            db.clone(),
            scanner.clone(),
            on_scan.clone(),
            WatchOptions::default(),
        ) {
            Ok(watcher) => (Some(watcher), None),
            Err(_) => {
                eprintln!("spotcastd: the folder watcher could not start");
                (
                    None,
                    Some(
                        "Changes to files are not noticed, because the folder watcher could \
                         not start. Restart Spotcast to try again."
                            .to_string(),
                    ),
                )
            }
        };
        let shared = Arc::new(Shared {
            db,
            names,
            scanner,
            queue,
            watcher: Mutex::new(watcher),
            watch_problem,
            on_scan,
            shutdown,
            stopping: false.into(),
            registry: Registry::default(),
        });
        let listener = match Listener::bind(&config.socket_path) {
            Ok(listener) => listener,
            Err(e) => {
                let mut engine = Engine::unbound(shared, &config, worker, lock_file);
                engine.stop_inner();
                return Err(e.into());
            }
        };
        let accept = spawn_accept(shared.clone(), listener)?;
        eprintln!("spotcastd: started");
        Ok(Engine {
            shared,
            socket_path: config.socket_path,
            accept: Some(accept),
            worker: Some(worker),
            lock_file: Some(lock_file),
        })
    }

    fn unbound(
        shared: Arc<Shared>,
        config: &Config,
        worker: Worker,
        lock_file: std::fs::File,
    ) -> Self {
        Engine {
            shared,
            socket_path: config.socket_path.clone(),
            accept: None,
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
        if self.accept.is_some() {
            // Wakes the accept thread, which sees the flag and ends.
            let _ = Stream::connect(&self.socket_path);
        }
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        self.shared.registry.close_all();
        self.shared.registry.wait_idle(STOP_WAIT);
        // The watcher cancels a running scan when it is dropped.
        drop(lock(&self.shared.watcher).take());
        if let Some(worker) = self.worker.take() {
            worker.stop();
        }
        if spotcast_platform::ipc::is_socket(&self.socket_path) {
            let _ = std::fs::remove_file(&self.socket_path);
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

fn open_database(data_dir: &Path) -> Result<Arc<Database>, StartError> {
    let path = data_dir.join("spotcast.db");
    // Created here so that it is private from the start.
    drop(private_file(&path)?);
    Ok(Arc::new(Database::open(&path)?))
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

fn spawn_accept(shared: Arc<Shared>, listener: Listener) -> Result<JoinHandle<()>, StartError> {
    std::thread::Builder::new()
        .name("spotcast-accept".into())
        .spawn(move || accept_loop(&shared, &listener))
        .map_err(Into::into)
}

fn accept_loop(shared: &Arc<Shared>, listener: &Listener) {
    loop {
        let stream = match listener.accept() {
            Ok(stream) => stream,
            Err(_) if shared.is_stopping() => return,
            Err(_) => {
                eprintln!("spotcastd: accepting a connection failed");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if shared.is_stopping() {
            return;
        }
        admit(shared, stream);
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
