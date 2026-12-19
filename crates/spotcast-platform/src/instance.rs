//! One program at a time: the lock file, and the leftover socket of a dead program.
//! Shared by the engine and the launcher.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::Path;

use crate::ipc;
use crate::private::private_file;
/// Why the lock could not be taken.
#[derive(Debug)]
pub enum LockError {
    /// Another program holds the lock.
    AlreadyRunning,
    Other(String),
}

impl From<io::Error> for LockError {
    fn from(e: io::Error) -> Self {
        LockError::Other(e.to_string())
    }
}

/// Takes the lock. It is held as long as the returned file is open, and the system
/// frees it if the program is killed.
pub fn take_lock(path: &Path) -> Result<File, LockError> {
    let file = private_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(LockError::AlreadyRunning),
        Err(TryLockError::Error(e)) => Err(LockError::Other(format!("cannot lock {path:?}: {e}"))),
    }
}

/// With the lock held, removes a socket file that nothing answers on. Anything that is
/// not a socket is never removed. `what` names the program ("engine"), `variable` the
/// setting that moves its socket, and both are only used in error messages.
pub fn clear_stale_socket(path: &Path, what: &str, variable: &str) -> Result<(), LockError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    if !ipc::is_socket(path) {
        return Err(LockError::Other(format!(
            "something that is not a socket is in the way of the {what} socket; \
             remove it, or set {variable} to another path"
        )));
    }
    match ipc::Stream::connect(path) {
        Ok(_) => Err(LockError::Other(format!(
            "another program is already answering on the {what} socket"
        ))),
        // Only "refused" means that nobody listens any more.
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path)?;
            Ok(())
        }
        Err(_) => Err(LockError::Other(format!(
            "cannot tell whether the {what} socket is in use, so it was left alone; \
             remove it if no {what} is running"
        ))),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_second_lock_is_refused_and_freed_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("engine.lock");
        let first = take_lock(&path).unwrap();
        assert!(matches!(take_lock(&path), Err(LockError::AlreadyRunning)));
        drop(first);
        assert!(take_lock(&path).is_ok());
    }

    #[test]
    fn a_missing_socket_is_fine() {
        let tmp = tempfile::tempdir().unwrap();
        clear_stale_socket(&tmp.path().join("none.sock"), "t", "V").unwrap();
    }

    #[test]
    fn a_dead_socket_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("e.sock");
        drop(ipc::Listener::bind(&path).unwrap());
        assert!(path.exists());
        clear_stale_socket(&path, "t", "V").unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_socket_that_answers_is_kept_and_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("e.sock");
        let _live = ipc::Listener::bind(&path).unwrap();
        assert!(clear_stale_socket(&path, "t", "V").is_err());
        assert!(path.exists());
    }

    #[test]
    fn a_socket_that_cannot_be_tried_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("e.sock");
        drop(ipc::Listener::bind(&path).unwrap());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        // Root can connect whatever the mode, and then sees a dead socket.
        if ipc::Stream::connect(&path).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied) {
            assert!(clear_stale_socket(&path, "t", "V").is_err());
            assert!(path.exists());
        }
    }

    #[test]
    fn anything_that_is_not_a_socket_is_never_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("precious.txt");
        fs::write(&file, b"keep me").unwrap();
        assert!(clear_stale_socket(&file, "t", "V").is_err());
        assert_eq!(fs::read(&file).unwrap(), b"keep me");
        assert!(clear_stale_socket(tmp.path(), "t", "V").is_err());
        assert!(tmp.path().exists());
        let link = tmp.path().join("link.sock");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(clear_stale_socket(&link, "t", "V").is_err());
        assert!(link.exists() && file.exists());
    }
}
