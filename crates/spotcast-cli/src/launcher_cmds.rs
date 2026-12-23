//! Commands that talk to the launcher window.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use spotcast_platform::ipc::Stream;
use spotcast_platform::paths;
use spotcast_proto::encode_line;
use spotcast_proto::launcher::{LauncherReply, LauncherRequest, parse_launcher_reply};

const LAUNCHER: &str = "spotcast-launcher";
const TIMEOUT: Duration = Duration::from_secs(3);

/// Shows the launcher if it is hidden and hides it if it is shown. If it is not running,
/// starts it, and it shows itself as soon as its page is ready.
pub fn toggle() -> Result<()> {
    let socket = paths::launcher_socket_path()?;
    match send(&socket, LauncherRequest::Toggle) {
        Ok(()) => Ok(()),
        Err(Failure::NotRunning) => start_launcher(),
        Err(Failure::Other(e)) => Err(e),
    }
}

enum Failure {
    /// Nothing listens on the socket.
    NotRunning,
    Other(anyhow::Error),
}

fn send(socket: &Path, request: LauncherRequest) -> Result<(), Failure> {
    let mut stream = Stream::connect(socket).map_err(|e| match e.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => Failure::NotRunning,
        _ => Failure::Other(anyhow!(e).context("cannot connect to the launcher")),
    })?;
    let other = |e: std::io::Error| Failure::Other(anyhow!(e));
    stream.set_read_timeout(Some(TIMEOUT)).map_err(other)?;
    stream.set_write_timeout(Some(TIMEOUT)).map_err(other)?;
    stream.write_all(&encode_line(&request)).map_err(other)?;
    let mut line = Vec::new();
    BufReader::new(stream)
        .read_until(b'\n', &mut line)
        .map_err(|e| Failure::Other(anyhow!(e).context("the launcher did not answer")))?;
    match parse_launcher_reply(&line) {
        Ok(LauncherReply::Done { .. }) => Ok(()),
        Ok(LauncherReply::Error { message }) => Err(Failure::Other(anyhow!("{message}"))),
        Err(_) => Err(Failure::Other(anyhow!(
            "the launcher sent a reply that cannot be read"
        ))),
    }
}

/// How long `toggle` waits for a launcher that it has just started to fail.
const EARLY_EXIT_WAIT: Duration = Duration::from_millis(500);

fn start_launcher() -> Result<()> {
    let exe = std::env::current_exe().ok();
    let program = find_launcher(
        exe.as_deref().and_then(Path::parent),
        std::env::var_os("PATH"),
    )
    .ok_or_else(|| {
        anyhow!(
            "cannot find {LAUNCHER}. It must be next to the spotcast program or on your PATH. \
             Build it with `npm ci && npm run build` in the app folder and \
             `cargo build --release -p {LAUNCHER}`, see docs/LAUNCHER.md"
        )
    })?;
    start_and_check(&program, &["--show"], EARLY_EXIT_WAIT)
}

/// Starts `program` and waits up to `wait` for it to end. If it ends with an error, that is
/// reported, with how to see why. A launcher that is still running after `wait` is left alone.
fn start_and_check(program: &Path, args: &[&str], wait: Duration) -> Result<()> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot start {}", program.display()))?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        if let Some(status) = child.try_wait().context("cannot check the launcher")? {
            if status.success() {
                return Ok(());
            }
            return Err(anyhow!(
                "The launcher stopped at once ({status}), so the window did not open. \
                 To see why, run `{LAUNCHER} --show` in a terminal."
            ));
        }
        if std::time::Instant::now() >= deadline {
            // Still running: it is the launcher. Its exit is not waited for here.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Puts the new program in its own process group, so that closing the terminal does not
/// stop it.
fn detach(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
    }
}

/// The launcher next to this program, otherwise the first one on the PATH.
fn find_launcher(own_folder: Option<&Path>, path: Option<OsString>) -> Option<PathBuf> {
    let file = format!("{LAUNCHER}{}", std::env::consts::EXE_SUFFIX);
    let next_to_us = own_folder.map(|folder| folder.join(&file));
    let on_path = path
        .iter()
        .flat_map(std::env::split_paths)
        .map(|folder| folder.join(&file));
    next_to_us
        .into_iter()
        .chain(on_path)
        .find(|candidate| candidate.is_file())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use spotcast_platform::ipc::Listener;
    use spotcast_proto::{Line, read_line};

    #[cfg(unix)]
    #[test]
    fn a_launcher_that_stops_at_once_with_an_error_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let failing = dir.path().join("failing-launcher");
        std::fs::write(&failing, "#!/bin/sh\nexit 3\n").unwrap();
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = start_and_check(&failing, &["--show"], EARLY_EXIT_WAIT).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("stopped at once"), "{text}");
        assert!(text.contains("spotcast-launcher"), "{text}");

        let running = dir.path().join("running-launcher");
        std::fs::write(&running, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&running, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::time::Instant::now();
        start_and_check(&running, &["--show"], EARLY_EXIT_WAIT).unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn the_launcher_is_found_next_to_us_first_then_on_the_path() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        assert_eq!(find_launcher(Some(a.path()), None), None);
        std::fs::write(b.path().join(LAUNCHER), b"").unwrap();
        let path = std::env::join_paths([b.path()]).unwrap();
        assert_eq!(
            find_launcher(Some(a.path()), Some(path.clone())),
            Some(b.path().join(LAUNCHER))
        );
        std::fs::write(a.path().join(LAUNCHER), b"").unwrap();
        assert_eq!(
            find_launcher(Some(a.path()), Some(path)),
            Some(a.path().join(LAUNCHER))
        );
    }

    #[test]
    fn a_missing_socket_means_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let result = send(&dir.path().join("none.sock"), LauncherRequest::Toggle);
        assert!(matches!(result, Err(Failure::NotRunning)));
    }

    #[test]
    fn a_dead_socket_means_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("l.sock");
        drop(Listener::bind(&path).unwrap());
        assert!(matches!(
            send(&path, LauncherRequest::Toggle),
            Err(Failure::NotRunning)
        ));
    }

    #[test]
    fn the_request_is_sent_and_the_reply_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("l.sock");
        let listener = Listener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut buf = Vec::new();
            assert!(matches!(
                read_line(&mut reader, &mut buf, 1024).unwrap(),
                Line::Data
            ));
            writer
                .write_all(&encode_line(&LauncherReply::Done { visible: true }))
                .unwrap();
            buf
        });
        assert!(send(&path, LauncherRequest::Toggle).is_ok());
        assert_eq!(server.join().unwrap(), b"{\"type\":\"toggle\"}");
    }

    #[test]
    fn an_error_reply_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("l.sock");
        let listener = Listener::bind(&path).unwrap();
        std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut line = Vec::new();
            BufReader::new(stream).read_until(b'\n', &mut line).unwrap();
            let reply = LauncherReply::Error {
                message: "no window".into(),
            };
            writer.write_all(&encode_line(&reply)).unwrap();
        });
        match send(&path, LauncherRequest::Toggle) {
            Err(Failure::Other(e)) => assert_eq!(e.to_string(), "no window"),
            _ => panic!("expected an error"),
        }
    }
}
