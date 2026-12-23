//! The background thread, and the signal it sleeps on.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{INDEX_CHECK_EVERY, POWER_CHECK_EVERY, Queue, Step};
use crate::error::{Error, Result};
use crate::user_settings::Battery;

const FIRST_ERROR_WAIT: Duration = Duration::from_secs(1);
const MAX_ERROR_WAIT: Duration = Duration::from_secs(60);
const MAX_REST: Duration = Duration::from_secs(30);
const REST_FACTOR: u32 = 3;
/// A sleep never runs longer than this, in case the clock was changed meanwhile.
const MAX_SLEEP: Duration = Duration::from_secs(3600);

/// How long to rest on battery after a batch that took `took`.
pub(super) fn rest_time(took: Duration) -> Duration {
    (took * REST_FACTOR).min(MAX_REST)
}

fn next_error_wait(wait: Duration) -> Duration {
    (wait * 2).min(MAX_ERROR_WAIT)
}

#[derive(Default)]
struct State {
    /// Goes up on every wake. A sleeper compares it with the value it saw before
    /// looking for work, so a wake in between is never lost.
    wakes: u64,
    stop: bool,
}

#[derive(Default)]
pub(super) struct Signal {
    state: Mutex<State>,
    changed: Condvar,
}

impl Signal {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn wake(&self) {
        self.lock().wakes += 1;
        self.changed.notify_all();
    }

    fn wakes(&self) -> u64 {
        self.lock().wakes
    }

    fn set_stop(&self, stop: bool) {
        self.lock().stop = stop;
        self.changed.notify_all();
    }

    fn stopped(&self) -> bool {
        self.lock().stop
    }

    /// Sleeps until `timeout` (for ever if `None`), a stop, or, if `wake_ends`, a wake
    /// after the count `seen`.
    fn sleep(&self, seen: u64, timeout: Option<Duration>, wake_ends: bool) {
        let deadline = timeout.map(|t| Instant::now() + t.min(MAX_SLEEP));
        let mut state = self.lock();
        loop {
            if state.stop || (wake_ends && state.wakes != seen) {
                return;
            }
            state = match deadline {
                None => self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return;
                    }
                    self.changed
                        .wait_timeout(state, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
    }
}

/// The running worker thread. Stopping lets the current batch finish first.
pub struct Worker {
    queue: Arc<Queue>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    pub(super) fn start(queue: &Arc<Queue>) -> Result<Self> {
        queue.signal.set_stop(false);
        let for_thread = Arc::clone(queue);
        let handle = std::thread::Builder::new()
            .name("spotcast-queue".into())
            .spawn(move || run_loop(&for_thread))
            .map_err(Error::Io)?;
        Ok(Self {
            queue: Arc::clone(queue),
            handle: Some(handle),
        })
    }

    /// Finishes the current batch, then stops the thread and waits for it.
    pub fn stop(mut self) {
        self.shut_down();
    }

    fn shut_down(&mut self) {
        self.queue.signal.set_stop(true);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shut_down();
    }
}

fn run_loop(queue: &Queue) {
    let signal = &queue.signal;
    let mut error_wait = FIRST_ERROR_WAIT;
    while !signal.stopped() {
        let seen = signal.wakes();
        match queue.run_once() {
            Ok(Step::Ran { took, .. }) => {
                error_wait = FIRST_ERROR_WAIT;
                if queue.power.on_battery() && queue.battery() == Battery::Slow {
                    let rested = Instant::now();
                    signal.sleep(seen, Some(rest_time(took)), false);
                    queue.add_rest(rested.elapsed());
                }
            }
            Ok(Step::Idle { next_due }) => {
                error_wait = FIRST_ERROR_WAIT;
                let due = next_due.map(|due| seconds_until(due, queue.clock.now()));
                // Held at the index limit: look at the size again now and then. Nothing
                // else wakes the worker when space comes back, except a removed folder.
                let size_check = queue.index_held().then_some(INDEX_CHECK_EVERY);
                signal.sleep(
                    seen,
                    earliest(earliest(due, size_check), queue.idle_hooks()),
                    true,
                );
            }
            Ok(Step::Paused) => {
                error_wait = FIRST_ERROR_WAIT;
                // Held by the battery setting: look at the power again soon, because no
                // wake comes when the power changes.
                let poll = queue.held_by_battery().then_some(POWER_CHECK_EVERY);
                signal.sleep(seen, earliest(poll, queue.idle_hooks()), true);
            }
            Err(_) => {
                signal.sleep(seen, Some(error_wait), true);
                error_wait = next_error_wait(error_wait);
            }
        }
    }
}

/// The shorter of two optional waits. None means no limit.
fn earliest(a: Option<Duration>, b: Option<Duration>) -> Option<Duration> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (one, None) | (None, one) => one,
    }
}

fn seconds_until(due: i64, now: i64) -> Duration {
    Duration::from_secs(u64::try_from(due.saturating_sub(now)).unwrap_or(0))
}
