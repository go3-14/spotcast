//! The applications the engine can search, kept up to date in the background.
//!
//! The list is read at start, on `warm_up`, and when a search asks for applications and
//! the list is older than `MAX_AGE`. A reload runs on its own thread. Only one runs at a
//! time, and nothing waits for one, so a search always answers with the list it has.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use spotcast_core::apps::{App, AppIndex};

/// A search that finds the list older than this starts a reload.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(10);

/// Where the applications come from. Tests give their own list.
pub type AppSource = Arc<dyn Fn() -> Vec<App> + Send + Sync>;

/// The applications of this computer, read from its desktop entries.
pub fn system_apps() -> AppSource {
    Arc::new(|| {
        spotcast_platform::apps::list()
            .into_iter()
            .map(|app| App {
                id: app.id,
                name: app.name,
                generic_name: app.generic_name,
                comment: app.comment,
                keywords: app.keywords,
                icon: app.icon,
            })
            .collect()
    })
}

/// A fixed list. Tests use it so that they do not read the system's applications.
pub fn fixed_apps(apps: Vec<App>) -> AppSource {
    Arc::new(move || apps.clone())
}

pub(crate) struct Catalog {
    source: AppSource,
    index: RwLock<Arc<AppIndex>>,
    /// When the list was last read. None until the first read finishes.
    loaded_at: Mutex<Option<Instant>>,
    reloading: AtomicBool,
}

/// Clears the flag when a reload ends, even if the source panicked.
struct ReloadGuard(Arc<Catalog>);

impl Drop for ReloadGuard {
    fn drop(&mut self) {
        self.0.reloading.store(false, Ordering::Release);
    }
}

impl Catalog {
    pub(crate) fn new(source: AppSource) -> Arc<Self> {
        Arc::new(Catalog {
            source,
            index: RwLock::new(Arc::new(AppIndex::default())),
            loaded_at: Mutex::new(None),
            reloading: AtomicBool::new(false),
        })
    }

    /// The list as it is now. Never waits for a reload.
    pub(crate) fn snapshot(&self) -> Arc<AppIndex> {
        self.index
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts a reload on a thread of its own, unless one is already running. Returns at
    /// once.
    pub(crate) fn reload_in_background(self: &Arc<Self>) {
        if self
            .reloading
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard = ReloadGuard(self.clone());
        let spawned = std::thread::Builder::new()
            .name("spotcast-apps".into())
            .spawn(move || {
                let catalog = guard.0.clone();
                let apps = (catalog.source)();
                *catalog
                    .index
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = Arc::new(AppIndex::new(apps));
                *catalog
                    .loaded_at
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
                drop(guard);
            });
        // A thread that cannot start leaves the flag set by the guard's drop, which
        // runs when the closure is dropped with the error.
        if spawned.is_err() {
            eprintln!("spotcastd: could not start a thread to read the applications");
        }
    }

    /// Starts a reload if the list is older than `age`, or was never read.
    pub(crate) fn reload_if_older_than(self: &Arc<Self>, age: Duration) {
        let stale = self
            .loaded_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none_or(|at| at.elapsed() > age);
        if stale {
            self.reload_in_background();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn app(id: &str) -> App {
        App {
            id: id.to_string(),
            name: id.to_string(),
            generic_name: None,
            comment: None,
            keywords: Vec::new(),
            icon: None,
        }
    }

    fn wait_for(what: &str, check: impl Fn() -> bool) {
        let start = Instant::now();
        while !check() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_reload_replaces_the_list() {
        let shared = Arc::new(Mutex::new(vec![app("one")]));
        let source_list = shared.clone();
        let catalog = Catalog::new(Arc::new(move || source_list.lock().unwrap().clone()));
        assert!(catalog.snapshot().is_empty());
        catalog.reload_in_background();
        wait_for("first read", || catalog.snapshot().contains("one"));
        shared.lock().unwrap().push(app("two"));
        catalog.reload_in_background();
        wait_for("second read", || catalog.snapshot().contains("two"));
    }

    #[test]
    fn only_one_reload_runs_at_a_time() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let release = Arc::new(AtomicBool::new(false));
        let gate = release.clone();
        let catalog = Catalog::new(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            while !gate.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            Vec::new()
        }));
        catalog.reload_in_background();
        wait_for("the first reload starts", || {
            calls.load(Ordering::SeqCst) == 1
        });
        // These return at once and start nothing while the first one is still running.
        catalog.reload_in_background();
        catalog.reload_if_older_than(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        release.store(true, Ordering::SeqCst);
        wait_for("the reload ends", || {
            !catalog.reloading.load(Ordering::SeqCst)
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_list_older_than_the_age_is_reloaded_and_a_fresh_one_is_not() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let catalog = Catalog::new(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }));
        catalog.reload_if_older_than(MAX_AGE);
        wait_for("first read", || calls.load(Ordering::SeqCst) == 1);
        wait_for("the flag clears", || {
            !catalog.reloading.load(Ordering::SeqCst)
        });
        catalog.reload_if_older_than(MAX_AGE);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "a fresh list is kept");
        catalog.reload_if_older_than(Duration::ZERO);
        wait_for("a stale list is read again", || {
            calls.load(Ordering::SeqCst) == 2
        });
    }

    #[test]
    fn a_panicking_source_does_not_block_later_reloads() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let catalog = Catalog::new(Arc::new(move || {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("the test wants this panic");
            }
            vec![app("after")]
        }));
        catalog.reload_in_background();
        wait_for("the flag clears after a panic", || {
            !catalog.reloading.load(Ordering::SeqCst)
        });
        catalog.reload_in_background();
        wait_for("a later reload works", || {
            catalog.snapshot().contains("after")
        });
    }
}
