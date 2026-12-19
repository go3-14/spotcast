//! One engine at a time: the lock file, and the leftover socket of a dead engine.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::Path;

use spotcast_platform::ipc;
use spotcast_platform::private::private_file;

use crate::StartError;

/// Takes the lock. It is held as long as the returned file is open, and the system
/// frees it if the engine is killed.
pub(crate) fn take_lock(path: &Path) -> Result<File, StartError> {
    let file = private_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(StartError::AlreadyRunning),
        Err(TryLockError::Error(e)) => Err(StartError::Other(format!(
            "cannot lock the engine lock file: {e}"
        ))),
    }
}

/// With the lock held, removes a socket file that nothing answers on. Anything that is
/// not a socket is never removed.
pub(crate) fn clear_stale_socket(path: &Path) -> Result<(), StartError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    if !ipc::is_socket(path) {
        return Err(StartError::Other(
            "something that is not a socket is in the way of the engine socket; \
             remove it, or set SPOTCAST_SOCKET to another path"
                .to_string(),
        ));
    }
    match ipc::Stream::connect(path) {
        Ok(_) => Err(StartError::Other(
            "another program is already answering on the engine socket".to_string(),
        )),
        // Only "refused" means that nobody listens any more.
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path)?;
            Ok(())
        }
        Err(_) => Err(StartError::Other(
            "cannot tell whether the engine socket is in use, so it was left alone; \
             remove it if no engine is running"
                .to_string(),
        )),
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
        assert!(matches!(take_lock(&path), Err(StartError::AlreadyRunning)));
        drop(first);
        assert!(take_lock(&path).is_ok());
    }

    #[test]
    fn a_missing_socket_is_fine() {
        let tmp = tempfile::tempdir().unwrap();
        clear_stale_socket(&tmp.path().join("none.sock")).unwrap();
    }

    #[test]
    fn a_dead_socket_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("e.sock");
        drop(ipc::Listener::bind(&path).unwrap());
        assert!(path.exists());
        clear_stale_socket(&path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_socket_that_answers_is_kept_and_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("e.sock");
        let _live = ipc::Listener::bind(&path).unwrap();
        assert!(clear_stale_socket(&path).is_err());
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
            assert!(clear_stale_socket(&path).is_err());
            assert!(path.exists());
        }
    }

    #[test]
    fn anything_that_is_not_a_socket_is_never_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("precious.txt");
        fs::write(&file, b"keep me").unwrap();
        assert!(clear_stale_socket(&file).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"keep me");
        assert!(clear_stale_socket(tmp.path()).is_err());
        assert!(tmp.path().exists());
        let link = tmp.path().join("link.sock");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(clear_stale_socket(&link).is_err());
        assert!(link.exists() && file.exists());
    }
}
