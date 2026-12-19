//! Watches the chosen folders and keeps the database in step with them.
//!
//! One thread does everything: full scans at the start and now and then, and partial
//! scans after events. The operating system part is behind `WatchBackend`.

mod backend;
mod pending;
mod worker;

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

pub use backend::{
    BackendFactory, EventSink, WatchBackend, WatchEvent, WatchFailure, system_backend,
};

use crate::db::Database;
use crate::error::{Error, Result};
use crate::scan::{ScanOptions, ScanReport, Scanner};
use worker::{MAX_QUEUED, Msg, Shared, Worker};

#[derive(Debug, Clone, Copy)]
pub struct WatchOptions {
    /// Scan after this long without a change.
    pub quiet: Duration,
    /// Scan this long after the first change at the latest.
    pub max_delay: Duration,
    /// Scan everything again this often.
    pub rescan_every: Duration,
    /// Look again at folders that are unavailable or read as empty this often.
    pub retry_unavailable: Duration,
    pub scan: ScanOptions,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            quiet: Duration::from_millis(300),
            max_delay: Duration::from_secs(1),
            rescan_every: Duration::from_secs(30 * 60),
            retry_unavailable: Duration::from_secs(30),
            scan: ScanOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchStatus {
    pub watched: u64,
    pub unwatched: u64,
    pub scanning: bool,
    /// A plain message about something that needs attention.
    pub problem: Option<String>,
}

pub struct FolderWatcher {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
}

impl FolderWatcher {
    /// Starts watching with the operating system's watcher. `on_scan` is called after
    /// each scan that changed something, from the watcher's thread.
    pub fn start(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        on_scan: Arc<dyn Fn(&ScanReport) + Send + Sync>,
        options: WatchOptions,
    ) -> Result<Self> {
        Self::start_with(db, scanner, on_scan, options, Box::new(system_backend))
    }

    /// Like `start`, with another backend.
    pub fn start_with(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        on_scan: Arc<dyn Fn(&ScanReport) + Send + Sync>,
        options: WatchOptions,
        backend: BackendFactory,
    ) -> Result<Self> {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::new());
        let sink: EventSink = {
            let (tx, shared) = (tx.clone(), shared.clone());
            Arc::new(move |event| send_event(&tx, &shared, event))
        };
        let backend = backend(sink)?;
        let worker = Worker::new(db, scanner, on_scan, options, backend, rx, shared.clone());
        let handle = std::thread::Builder::new()
            .name("spotcast-watch".into())
            .spawn(move || worker.run())
            .map_err(Error::Io)?;
        Ok(Self {
            tx,
            shared,
            handle: Some(handle),
        })
    }

    /// Call after adding or removing a chosen folder.
    pub fn folders_changed(&self) {
        let _ = self.tx.send(Msg::FoldersChanged);
    }

    /// Scans everything again soon.
    pub fn rescan(&self) {
        let _ = self.tx.send(Msg::Rescan);
    }

    /// Never waits for a scan.
    pub fn status(&self) -> WatchStatus {
        self.shared
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Cancels a running scan and waits for the thread to end.
    pub fn stop(self) {}
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        let _ = self.tx.send(Msg::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Queues an event, unless too many are waiting. Then it is dropped and the thread
/// scans everything instead, so memory stays bounded.
fn send_event(tx: &Sender<Msg>, shared: &Shared, event: WatchEvent) {
    if shared.queued.fetch_add(1, Ordering::Relaxed) >= MAX_QUEUED {
        shared.queued.fetch_sub(1, Ordering::Relaxed);
        shared.overflow.store(true, Ordering::Relaxed);
        return;
    }
    if tx.send(Msg::Event(event)).is_err() {
        shared.queued.fetch_sub(1, Ordering::Relaxed);
    }
}
