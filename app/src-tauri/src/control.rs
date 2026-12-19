//! The launcher's control socket. A client that sends junk, a huge line or nothing must
//! neither block nor crash the launcher, so every connection has its own thread, a
//! deadline, a size limit and a cap on how many may be open at once.

use std::io::{self, BufReader, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use spotcast_platform::ipc::{Listener, Stream};
use spotcast_proto::launcher::{
    LauncherReply, LauncherRequest, MAX_LAUNCHER_REQUEST_BYTES, parse_launcher_request,
};
use spotcast_proto::{Line, encode_line, read_line};

/// How long one connection may stay open in all.
pub const CONNECTION_TIME: Duration = Duration::from_secs(5);
/// How many connections are served at the same time. Others are closed at once.
const MAX_CONNECTIONS: usize = 8;
/// How many requests one connection may make.
const MAX_REQUESTS: usize = 16;

/// Answers one request. It may take a moment, as it waits for the window.
pub trait Handler: Send + Sync + 'static {
    fn handle(&self, request: LauncherRequest) -> LauncherReply;
}

impl<F> Handler for F
where
    F: Fn(LauncherRequest) -> LauncherReply + Send + Sync + 'static,
{
    fn handle(&self, request: LauncherRequest) -> LauncherReply {
        self(request)
    }
}

/// Accepts connections until the listener fails or is closed.
pub fn serve(listener: &Listener, handler: Arc<dyn Handler>, connection_time: Duration) {
    let open = Arc::new(AtomicUsize::new(0));
    while let Ok(stream) = listener.accept() {
        if open.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let handler = handler.clone();
        let counter = open.clone();
        let spawned = std::thread::Builder::new()
            .name("launcher-conn".into())
            .spawn(move || {
                let _ = talk(stream, handler.as_ref(), connection_time);
                counter.fetch_sub(1, Ordering::AcqRel);
            });
        if spawned.is_err() {
            open.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// A reader that stops, with a timeout error, once the deadline has passed. The deadline
/// is for the whole connection, so a client that sends one byte at a time cannot keep it.
struct Deadline {
    stream: Stream,
    end: Instant,
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

fn talk(stream: Stream, handler: &dyn Handler, connection_time: Duration) -> io::Result<()> {
    let mut writer = stream.try_clone()?;
    writer.set_write_timeout(Some(connection_time))?;
    let mut reader = BufReader::new(Deadline {
        stream,
        end: Instant::now() + connection_time,
    });
    let mut buf = Vec::new();
    for _ in 0..MAX_REQUESTS {
        let reply = match read_line(&mut reader, &mut buf, MAX_LAUNCHER_REQUEST_BYTES)? {
            Line::Eof => return Ok(()),
            Line::TooLong => error("that request is too long"),
            Line::Data => match parse_launcher_request(&buf) {
                Ok(request) => handler.handle(request),
                Err(_) => error("that is not a launcher request"),
            },
        };
        writer.write_all(&encode_line(&reply))?;
        writer.flush()?;
    }
    Ok(())
}

fn error(message: &str) -> LauncherReply {
    LauncherReply::Error {
        message: message.to_string(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use spotcast_proto::launcher::parse_launcher_reply;
    use std::io::BufRead;

    struct Fixture {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
    }

    /// A server whose handler says "visible" for show and toggle.
    fn start(connection_time: Duration) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("l.sock");
        let listener = Listener::bind(&path).unwrap();
        std::thread::spawn(move || {
            serve(
                &listener,
                Arc::new(|request| LauncherReply::Done {
                    visible: matches!(request, LauncherRequest::Show | LauncherRequest::Toggle),
                }),
                connection_time,
            );
        });
        Fixture { _dir: dir, path }
    }

    fn ask(path: &std::path::Path, bytes: &[u8]) -> Option<LauncherReply> {
        let mut stream = Stream::connect(path).unwrap();
        stream.write_all(bytes).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).ok()?;
        parse_launcher_reply(line.as_bytes()).ok()
    }

    #[test]
    fn requests_get_their_replies() {
        let f = start(CONNECTION_TIME);
        assert_eq!(
            ask(&f.path, b"{\"type\":\"toggle\"}\n"),
            Some(LauncherReply::Done { visible: true })
        );
        assert_eq!(
            ask(&f.path, b"{\"type\":\"hide\"}\n"),
            Some(LauncherReply::Done { visible: false })
        );
    }

    #[test]
    fn junk_gets_an_error_and_the_next_client_is_served() {
        let f = start(CONNECTION_TIME);
        assert!(matches!(
            ask(&f.path, b"GET / HTTP/1.1\n"),
            Some(LauncherReply::Error { .. })
        ));
        assert!(matches!(
            ask(&f.path, b"\xff\xfe\x00\n"),
            Some(LauncherReply::Error { .. })
        ));
        assert!(ask(&f.path, b"{\"type\":\"show\"}\n").is_some());
    }

    #[test]
    fn a_huge_line_is_refused_without_being_kept() {
        let f = start(CONNECTION_TIME);
        let mut huge = vec![b'x'; 5 * 1024 * 1024];
        huge.push(b'\n');
        assert!(matches!(
            ask(&f.path, &huge),
            Some(LauncherReply::Error { .. })
        ));
        assert!(ask(&f.path, b"{\"type\":\"show\"}\n").is_some());
    }

    #[test]
    fn a_client_that_sends_nothing_is_dropped_after_the_deadline() {
        let f = start(Duration::from_millis(200));
        let silent = Stream::connect(&f.path).unwrap();
        let started = Instant::now();
        let mut line = String::new();
        // The server closes the connection, so this read ends by itself.
        let read = BufReader::new(silent).read_line(&mut line);
        assert!(matches!(read, Ok(0)), "{read:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
        // Meanwhile nobody else was blocked.
        assert!(ask(&f.path, b"{\"type\":\"show\"}\n").is_some());
    }

    #[test]
    fn a_client_that_sends_one_byte_at_a_time_is_dropped_too() {
        let f = start(Duration::from_millis(300));
        let mut slow = Stream::connect(&f.path).unwrap();
        let started = Instant::now();
        for _ in 0..40 {
            if slow.write_all(b" ").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(ask(&f.path, b"{\"type\":\"show\"}\n").is_some());
    }

    #[test]
    fn many_silent_clients_do_not_stop_a_new_one_for_long() {
        let f = start(Duration::from_millis(300));
        let _silent: Vec<Stream> = (0..20).map(|_| Stream::connect(&f.path).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(500));
        assert!(ask(&f.path, b"{\"type\":\"show\"}\n").is_some());
    }
}
