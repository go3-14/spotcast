//! State shared by all connections.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use spotcast_core::names::NameIndex;
use spotcast_core::scan::{ScanReport, Scanner};
use spotcast_core::watch::{FolderWatcher, WatchStatus};
use spotcast_core::{ChangeSink, Database, Queue};
use spotcast_platform::ipc::Stream;

use crate::apps::Catalog;
use crate::image_text::TextReaderSource;
use crate::passage_embed::PassageModelSource;
use crate::passage_index::PassageIndex;
use crate::pdf::LibrarySource;
use crate::photo_index::PhotoIndex;
use crate::photos::ImageModelSource;
use crate::query_model::QueryModel;
use crate::ranking::Usages;

/// The most connections at once.
pub(crate) const MAX_CONNECTIONS: usize = 32;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks the engine to stop. Clones share one request.
#[derive(Clone, Default)]
pub struct ShutdownHandle {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl ShutdownHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trigger(&self) {
        *lock(&self.inner.0) = true;
        self.inner.1.notify_all();
    }

    pub fn is_triggered(&self) -> bool {
        *lock(&self.inner.0)
    }

    pub fn wait(&self) {
        let mut asked = lock(&self.inner.0);
        while !*asked {
            asked = self
                .inner
                .1
                .wait(asked)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// The open connections. Their streams are kept so that stopping can close them.
#[derive(Default)]
pub(crate) struct Registry {
    streams: Mutex<(u64, HashMap<u64, Stream>)>,
    idle: Condvar,
}

impl Registry {
    /// Counts a new connection, or returns None if there are too many.
    pub(crate) fn admit(&self, stream: &Stream) -> Option<u64> {
        let mut state = lock(&self.streams);
        if state.1.len() >= MAX_CONNECTIONS {
            return None;
        }
        let copy = stream.try_clone().ok()?;
        state.0 += 1;
        let id = state.0;
        state.1.insert(id, copy);
        Some(id)
    }

    pub(crate) fn release(&self, id: u64) {
        let mut state = lock(&self.streams);
        state.1.remove(&id);
        if state.1.is_empty() {
            self.idle.notify_all();
        }
    }

    pub(crate) fn close_all(&self) {
        for stream in lock(&self.streams).1.values() {
            let _ = stream.close();
        }
    }

    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.streams);
        while !state.1.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .idle
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

/// Releases a connection's place when its thread ends, even by a panic.
pub(crate) struct Admission {
    pub(crate) shared: Arc<Shared>,
    pub(crate) id: u64,
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.shared.registry.release(self.id);
    }
}

pub(crate) struct Shared {
    pub db: Arc<Database>,
    pub names: Arc<NameIndex>,
    pub photo_index: Arc<PhotoIndex>,
    /// Passage vectors of the current text model, for meaning search.
    pub passage_index: Arc<PassageIndex>,
    /// Where the text model comes from, for `status`.
    pub passage_models: Arc<dyn PassageModelSource>,
    /// Tells every in-memory copy about removed files.
    pub sink: Arc<dyn ChangeSink>,
    pub scanner: Arc<Scanner>,
    pub queue: Arc<Queue>,
    pub photo_models: Arc<dyn ImageModelSource>,
    /// Where the PDF library is looked for, for `status`.
    pub pdf_library: Arc<dyn LibrarySource>,
    pub query_model: Arc<QueryModel>,
    /// The text model for queries in meaning search.
    pub meaning_model: Arc<QueryModel>,
    /// The reader of text in pictures, for `status` and for new folders.
    pub text_reader: Arc<dyn TextReaderSource>,
    /// Set when the last meaning search could not use its model.
    pub meaning_search_failed: AtomicBool,
    /// Set when the last photo search could not use the text model.
    pub photo_search_failed: AtomicBool,
    pub watcher: Mutex<Option<FolderWatcher>>,
    /// Set when the system's watching could not start.
    pub watch_problem: Option<String>,
    pub on_scan: Arc<dyn Fn(&ScanReport) + Send + Sync>,
    pub shutdown: ShutdownHandle,
    /// Set when the engine is stopping. Scans started here watch it too.
    pub stopping: AtomicBool,
    pub registry: Registry,
    /// The home folder, for `in:~/...` filters.
    pub home_dir: Option<PathBuf>,
    /// The applications, reloaded in the background.
    pub apps: Arc<Catalog>,
    /// What the user has opened, for ranking. Changes are made under this lock.
    pub usages: Usages,
    /// The user's settings, as last saved.
    pub settings: Mutex<spotcast_core::user_settings::UserSettings>,
    /// The database was damaged and was made again when this engine started.
    pub index_rebuilt: bool,
    /// And not all of the chosen folders could be read from the damaged one.
    pub folders_lost: bool,
}

impl Shared {
    pub(crate) fn folders_changed(&self) {
        if let Some(watcher) = lock(&self.watcher).as_ref() {
            watcher.folders_changed();
        }
    }

    pub(crate) fn rescan(&self) {
        if let Some(watcher) = lock(&self.watcher).as_ref() {
            watcher.rescan();
        }
    }

    pub(crate) fn watch_status(&self) -> WatchStatus {
        let mut status = match lock(&self.watcher).as_ref() {
            Some(watcher) => watcher.status(),
            None => WatchStatus::default(),
        };
        if status.problem.is_none() {
            status.problem = self.watch_problem.clone();
        }
        status
    }
}
