//! Starting, timing and stopping the child programs of this module. Reading text and
//! rendering pages both run the engine's own program as a child, so both share these.

use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::{Child as Process, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use spotcast_core::queue::Stopping;

/// Starts `exe` with `args`, writes `input` to its stdin and closes it. Its stdout is piped
/// for the caller to read, and its stderr is discarded, so nothing from it reaches a log.
pub(super) fn spawn(exe: &Path, args: &[&std::ffi::OsStr], input: &[u8]) -> io::Result<Process> {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        // A short input fits in the pipe, so this does not wait. A child that has already
        // gone makes it fail, which the caller sees when it reads the output.
        let _ = stdin.write_all(input);
    }
    Ok(child)
}

/// One line without its newline, or None at the end. A line longer than `max` is an error,
/// so a child cannot make the engine hold unbounded memory.
pub(super) fn read_line_capped(
    reader: &mut impl BufRead,
    max: usize,
) -> io::Result<Option<Vec<u8>>> {
    let too_long = || io::Error::new(io::ErrorKind::InvalidData, "line too long");
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        if let Some(at) = available.iter().position(|b| *b == b'\n') {
            if line.len() + at > max {
                return Err(too_long());
            }
            line.extend_from_slice(&available[..at]);
            reader.consume(at + 1);
            return Ok(Some(line));
        }
        let n = available.len();
        if line.len() + n > max {
            return Err(too_long());
        }
        line.extend_from_slice(available);
        reader.consume(n);
    }
}

/// Why `receive` gave up.
pub(super) enum GaveUp {
    /// The engine is stopping.
    Stopped,
    /// The deadline passed.
    TooLate,
    /// The sender is gone.
    Closed,
}

/// Waits for the next message until the deadline, and looks for a stop meanwhile.
pub(super) fn receive<T>(
    rx: &Receiver<T>,
    deadline: Instant,
    stop: &Stopping,
) -> Result<T, GaveUp> {
    loop {
        if stop.is_set() {
            return Err(GaveUp::Stopped);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(message) => return Ok(message),
            Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            Err(RecvTimeoutError::Timeout) => return Err(GaveUp::TooLate),
            Err(RecvTimeoutError::Disconnected) => return Err(GaveUp::Closed),
        }
    }
}

/// Waits for the child to exit, up to the deadline. None if it did not.
pub(super) fn wait_until(child: &mut Process, deadline: Instant) -> Option<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => return None,
        }
    }
}

/// Kills the child and reaps it, so that no process is left behind.
pub(super) fn kill(child: &mut Process) {
    let _ = child.kill();
    let _ = child.wait();
}
