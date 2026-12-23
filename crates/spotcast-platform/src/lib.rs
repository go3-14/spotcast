//! OS-specific code: open, reveal, apps, autostart and power.

pub mod appimage;
pub mod apps;
pub mod instance;
pub mod ipc;
pub mod launch;
pub mod memory;
pub mod open;
pub mod open_at;
pub mod paths;
pub mod power;
pub mod private;
pub mod regular;
pub mod service;

#[cfg(all(test, unix))]
#[path = "../../../test-support/script.rs"]
mod test_script;

/// Tests that write a program and run it, or start one, hold this lock. A fork in another
/// test can keep a newly written file open for a moment, and then running that file fails
/// with "text file busy". `test_script::write_program` avoids that also without the lock.
#[cfg(test)]
pub(crate) fn spawn_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
