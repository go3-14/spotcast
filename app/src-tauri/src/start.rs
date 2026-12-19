//! Starting up: one launcher at a time, the control socket, then the window.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use spotcast_platform::instance::{self, LockError};
use spotcast_platform::ipc::{Listener, Stream};
use spotcast_platform::paths;
use spotcast_platform::private::private_dir;
use spotcast_proto::encode_line;
use spotcast_proto::launcher::{LauncherReply, LauncherRequest, parse_launcher_reply};

use crate::window;

/// How long a second launcher waits for the first one to start listening.
const FIRST_LAUNCHER_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Open the window as soon as the page is ready.
    pub show: bool,
}

impl Options {
    pub fn from_args(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut options = Options::default();
        for arg in args {
            match arg.as_str() {
                "--show" => options.show = true,
                other => {
                    return Err(format!(
                        "unknown argument {other:?}; the only one is --show"
                    ));
                }
            }
        }
        Ok(options)
    }
}

/// Whether `SPOTCAST_LAUNCHER_TIMING=1` asks for timings on stderr.
pub fn timing_enabled() -> bool {
    std::env::var_os("SPOTCAST_LAUNCHER_TIMING").is_some_and(|v| v == "1")
}

pub fn run(options: Options) -> Result<()> {
    let socket = paths::launcher_socket_path()?;
    let folder = socket.parent().map(Path::to_path_buf);
    if let Some(folder) = &folder {
        if paths::launcher_socket_is_default() {
            private_dir(folder)?;
        } else {
            std::fs::create_dir_all(folder)?;
        }
    }
    let lock_path = socket.with_extension("lock");
    let _lock = match instance::take_lock(&lock_path) {
        Ok(lock) => lock,
        Err(LockError::AlreadyRunning) => {
            // A launcher is running. Asking it to show is what the user wants.
            return ask_first_launcher_to_show(&socket);
        }
        Err(LockError::Other(message)) => bail!("{message}"),
    };
    instance::clear_stale_socket(&socket, "launcher", paths::LAUNCHER_SOCKET_VAR)
        .map_err(|e| anyhow::anyhow!("{}", lock_error_text(e)))?;
    let listener = Listener::bind(&socket).with_context(|| {
        format!(
            "cannot listen on the launcher socket; set {} to another path",
            paths::LAUNCHER_SOCKET_VAR
        )
    })?;
    let result = window::run(options, listener);
    let _ = std::fs::remove_file(&socket);
    result
}

fn lock_error_text(e: LockError) -> String {
    match e {
        LockError::AlreadyRunning => "another launcher is running".to_string(),
        LockError::Other(message) => message,
    }
}

/// Sends `show` to the launcher that holds the lock. It may not listen yet, if it was
/// started a moment ago.
fn ask_first_launcher_to_show(socket: &Path) -> Result<()> {
    let started = Instant::now();
    loop {
        match send(socket, LauncherRequest::Show) {
            Ok(_) => return Ok(()),
            Err(e) if started.elapsed() > FIRST_LAUNCHER_WAIT => {
                return Err(e).context("the launcher is running but does not answer");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn send(socket: &Path, request: LauncherRequest) -> Result<LauncherReply> {
    let mut stream = Stream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(&encode_line(&request))?;
    let mut line = Vec::new();
    BufReader::new(stream).read_until(b'\n', &mut line)?;
    Ok(parse_launcher_reply(&line)?)
}
