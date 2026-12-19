//! Local sockets between the engine and its clients.
//!
//! Unix sockets work. On other systems every function fails with an "unsupported"
//! error, so that the rest of the workspace still builds. See issue #38.

use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::net as sys;

#[cfg(not(unix))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "local sockets are unsupported on this system for now, see issue #38",
    )
}

/// Accepts connections.
#[derive(Debug)]
pub struct Listener {
    #[cfg(unix)]
    inner: sys::UnixListener,
    #[cfg(not(unix))]
    inner: Never,
}

/// Ends a blocked `Listener::accept`, from any thread, without needing the socket file.
#[derive(Debug)]
pub struct ListenerCloser {
    #[cfg(unix)]
    inner: sys::UnixStream,
    #[cfg(not(unix))]
    inner: Never,
}

impl ListenerCloser {
    /// Shuts the listening socket down. A thread blocked in `accept` returns an error,
    /// and so does any later `accept`.
    pub fn close(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.shutdown(std::net::Shutdown::Both)
        }
        #[cfg(not(unix))]
        match self.inner {}
    }
}

/// One connection. Reading and writing may happen on clones, from different threads.
#[derive(Debug)]
pub struct Stream {
    #[cfg(unix)]
    inner: sys::UnixStream,
    #[cfg(not(unix))]
    inner: Never,
}

/// A type with no values, for systems where sockets are unsupported.
#[cfg(not(unix))]
#[derive(Debug)]
enum Never {}

impl Listener {
    /// Binds the socket. The file must not exist. Its mode is set to 0600.
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            crate::paths::check_socket_path(path)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            let inner = sys::UnixListener::bind(path)?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Self { inner })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(unsupported())
        }
    }

    /// A handle that can end `accept`.
    pub fn closer(&self) -> io::Result<ListenerCloser> {
        #[cfg(unix)]
        {
            use std::os::fd::OwnedFd;
            // The same socket, seen as a stream, so that it can be shut down.
            let copy = self.inner.try_clone()?;
            Ok(ListenerCloser {
                inner: sys::UnixStream::from(OwnedFd::from(copy)),
            })
        }
        #[cfg(not(unix))]
        match self.inner {}
    }

    pub fn accept(&self) -> io::Result<Stream> {
        #[cfg(unix)]
        {
            Ok(Stream {
                inner: self.inner.accept()?.0,
            })
        }
        #[cfg(not(unix))]
        match self.inner {}
    }
}

impl Stream {
    pub fn connect(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                inner: sys::UnixStream::connect(path)?,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(unsupported())
        }
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                inner: self.inner.try_clone()?,
            })
        }
        #[cfg(not(unix))]
        match self.inner {}
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_read_timeout(timeout)
        }
        #[cfg(not(unix))]
        {
            let _ = timeout;
            match self.inner {}
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_write_timeout(timeout)
        }
        #[cfg(not(unix))]
        {
            let _ = timeout;
            match self.inner {}
        }
    }

    /// Closes both directions. A thread blocked in `read` on a clone then returns.
    pub fn close(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.shutdown(std::net::Shutdown::Both)
        }
        #[cfg(not(unix))]
        match self.inner {}
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        #[cfg(unix)]
        {
            self.inner.read(buf)
        }
        #[cfg(not(unix))]
        {
            let _ = buf;
            match self.inner {}
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(unix)]
        {
            self.inner.write(buf)
        }
        #[cfg(not(unix))]
        {
            let _ = buf;
            match self.inner {}
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.flush()
        }
        #[cfg(not(unix))]
        match self.inner {}
    }
}

#[cfg(unix)]
mod fs_checks {
    use std::os::unix::fs::FileTypeExt;
    use std::path::Path;

    /// Whether the path is a socket file. A symlink is not followed.
    pub fn is_socket(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
    }
}

/// Whether the path is a socket file. A symlink is not followed. Always false on
/// systems without sockets.
pub fn is_socket(path: &Path) -> bool {
    #[cfg(unix)]
    {
        fs_checks::is_socket(path)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn lines_travel_both_ways_and_the_socket_is_private() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.sock");
        let listener = Listener::bind(&path).unwrap();
        assert!(is_socket(&path));
        assert!(!is_socket(tmp.path()));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let server = std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            writer.write_all(line.to_uppercase().as_bytes()).unwrap();
        });
        let mut client = Stream::connect(&path).unwrap();
        client.write_all(b"hello\n").unwrap();
        let mut reply = String::new();
        BufReader::new(client.try_clone().unwrap())
            .read_line(&mut reply)
            .unwrap();
        assert_eq!(reply, "HELLO\n");
        server.join().unwrap();
    }

    #[test]
    fn close_ends_a_blocked_accept_even_after_the_socket_file_is_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.sock");
        let listener = Listener::bind(&path).unwrap();
        let closer = listener.closer().unwrap();
        std::fs::remove_file(&path).unwrap();
        let blocked = std::thread::spawn(move || listener.accept().is_err());
        std::thread::sleep(Duration::from_millis(100));
        closer.close().unwrap();
        assert!(blocked.join().unwrap());
    }

    #[test]
    fn close_before_accept_makes_accept_fail_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = Listener::bind(&tmp.path().join("t.sock")).unwrap();
        listener.closer().unwrap().close().unwrap();
        assert!(listener.accept().is_err());
    }

    #[test]
    fn close_wakes_a_blocked_reader() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.sock");
        let listener = Listener::bind(&path).unwrap();
        let client = Stream::connect(&path).unwrap();
        let _server_side = listener.accept().unwrap();
        let mut reader = client.try_clone().unwrap();
        let blocked = std::thread::spawn(move || reader.read(&mut [0u8; 8]).unwrap_or(0));
        std::thread::sleep(Duration::from_millis(50));
        client.close().unwrap();
        assert_eq!(blocked.join().unwrap(), 0);
    }

    #[test]
    fn a_path_that_is_too_long_is_refused_clearly() {
        let long = Path::new("/tmp").join("a".repeat(150)).join("x.sock");
        let err = Listener::bind(&long).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("SPOTCAST_SOCKET"));
    }

    #[test]
    fn connecting_to_a_missing_socket_fails() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(Stream::connect(&tmp.path().join("none.sock")).is_err());
    }
}

#[cfg(all(test, not(unix)))]
mod tests {
    use super::*;

    #[test]
    fn every_function_says_unsupported() {
        let path = Path::new("x.sock");
        assert_eq!(
            Listener::bind(path).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        let err = Stream::connect(path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        assert!(err.to_string().contains("#38"));
        assert!(!is_socket(path));
    }
}
