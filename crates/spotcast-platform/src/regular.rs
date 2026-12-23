//! Opens a regular file without ever blocking. A named pipe, a socket or a device can
//! replace a file between the check and the open, and opening a named pipe for reading
//! waits for a writer for ever. See "Broken and hostile files" in `docs/ENGINE.md`.

use std::fs::File;
use std::io;
use std::path::Path;

/// `O_NONBLOCK`, which makes `open` return at once for a pipe, a socket or a device. It
/// has no effect on a regular file.
#[cfg(target_os = "linux")]
const O_NONBLOCK: i32 = 0o4000;
#[cfg(target_os = "macos")]
const O_NONBLOCK: i32 = 0x0004;

/// Opens `path` for reading, and fails unless the opened file is a regular file. The
/// check is made on the open file, so a replacement made after the check cannot make
/// the read block. Other systems have no such flag, so there the open is checked only
/// after it is made.
pub fn open_regular(path: &Path) -> io::Result<File> {
    let file = open_nonblocking(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_nonblocking(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_nonblocking(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_regular_file_opens_and_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"hello").unwrap();
        let mut text = String::new();
        io::Read::read_to_string(&mut open_regular(&path).unwrap(), &mut text).unwrap();
        assert_eq!(text, "hello");
    }

    #[test]
    fn a_missing_file_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let err = open_regular(&dir.path().join("missing")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(open_regular(dir.path()).is_err());
    }

    /// A named pipe with no writer. A blocking open would wait here for ever, so the test
    /// would hang: the test is only run where `mkfifo` exists, and it fails at once when
    /// the open does not block.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_named_pipe_is_refused_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipe.txt");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(open_regular(&path).is_err());
    }
}
