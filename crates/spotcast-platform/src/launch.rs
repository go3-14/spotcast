//! Starting a program that must keep running after Spotcast stops.
//!
//! The program runs without a shell, so names with spaces, quotes or leading dashes reach
//! it unchanged. When the user has a systemd session, the program is put in its own scope
//! under `app.slice`. Then stopping Spotcast, or its service, does not stop the program.

#[cfg(unix)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::io;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

/// Starts `argv[0]` with the other items as its arguments, and returns without waiting for
/// it. `argv[0]` must be an absolute path to a program, or a program name found on `PATH`.
/// A missing program is an error, not a silent failure.
pub fn spawn_detached(argv: &[OsString], working_dir: Option<&Path>) -> io::Result<()> {
    #[cfg(unix)]
    {
        let path_var = std::env::var_os("PATH");
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
        spawn_with(
            argv,
            working_dir,
            path_var.as_deref(),
            runtime_dir.as_deref(),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (argv, working_dir);
        Err(unsupported())
    }
}

#[cfg(not(unix))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "starting programs in the background is not supported on this system yet",
    )
}

/// The real spawn, with the search path and runtime folder passed in so tests can choose them.
#[cfg(unix)]
fn spawn_with(
    argv: &[OsString],
    working_dir: Option<&Path>,
    path_var: Option<&OsStr>,
    runtime_dir: Option<&OsStr>,
) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let Some((name, rest)) = argv.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "there is no program to start",
        ));
    };
    let program = find_program(name, path_var)?;
    let systemd = use_systemd(runtime_dir, path_var);
    let words = command_words(&program, rest, systemd);

    let mut command = Command::new(&words[0]);
    command
        .args(&words[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own process group, so a signal sent to ours does not reach it.
        .process_group(0);
    if let Some(dir) = working_dir.filter(|dir| dir.is_dir()) {
        command.current_dir(dir);
    }
    let mut child = command.spawn()?;
    // Waiting on a small thread means the child never becomes a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The full command to run, first word included. With `systemd` the program runs inside
/// `systemd-run --user --scope`, so it is not part of Spotcast's own unit.
#[cfg(unix)]
pub(crate) fn command_words(program: &Path, args: &[OsString], systemd: bool) -> Vec<OsString> {
    let mut words: Vec<OsString> = Vec::new();
    if systemd {
        for word in [
            "systemd-run",
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--slice=app.slice",
            "--",
        ] {
            words.push(word.into());
        }
    }
    words.push(program.as_os_str().to_owned());
    words.extend(args.iter().cloned());
    words
}

/// Whether to use systemd. It needs a user session manager (its socket lives in the runtime
/// folder) and the `systemd-run` program.
#[cfg(unix)]
pub(crate) fn use_systemd(runtime_dir: Option<&OsStr>, path_var: Option<&OsStr>) -> bool {
    let Some(runtime) = runtime_dir else {
        return false;
    };
    Path::new(runtime).join("systemd").join("private").exists()
        && find_program(OsStr::new("systemd-run"), path_var).is_ok()
}

/// The program to run: an absolute path to an executable file, or a name looked up on
/// `PATH`. A relative path with folders in it is refused, so the current folder is never used.
#[cfg(unix)]
pub(crate) fn find_program(name: &OsStr, path_var: Option<&OsStr>) -> io::Result<PathBuf> {
    let as_path = Path::new(name);
    if as_path.is_absolute() {
        return if is_executable(as_path) {
            Ok(as_path.to_path_buf())
        } else {
            Err(not_found(name))
        };
    }
    if as_path.components().count() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the program must be an absolute path or a name on the search path",
        ));
    }
    let dirs = path_var.map(std::env::split_paths).into_iter().flatten();
    for dir in dirs {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Ok(candidate);
        }
    }
    Err(not_found(name))
}

#[cfg(unix)]
fn not_found(name: &OsStr) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("cannot find the program {}", name.to_string_lossy()),
    )
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_direct_command_has_no_wrapper() {
        let args = words(&["--", "-x", "a b", "'q'", "\"d\""]);
        assert_eq!(
            command_words(Path::new("/usr/bin/touch"), &args, false),
            words(&["/usr/bin/touch", "--", "-x", "a b", "'q'", "\"d\""])
        );
    }

    #[test]
    fn a_systemd_command_runs_inside_an_app_scope() {
        let args = words(&["-x"]);
        assert_eq!(
            command_words(Path::new("/usr/bin/touch"), &args, true),
            words(&[
                "systemd-run",
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--slice=app.slice",
                "--",
                "/usr/bin/touch",
                "-x",
            ])
        );
    }

    #[test]
    fn systemd_is_used_only_with_a_session_and_the_program() {
        let _guard = crate::spawn_guard();
        let runtime = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let no_session = Some(runtime.path().as_os_str());
        assert!(!use_systemd(None, None));
        assert!(!use_systemd(no_session, Some(bin.path().as_os_str())));

        std::fs::create_dir_all(runtime.path().join("systemd").join("private")).unwrap();
        assert!(!use_systemd(no_session, Some(bin.path().as_os_str())));

        make_program(&bin.path().join("systemd-run"), "exit 0\n");
        assert!(use_systemd(no_session, Some(bin.path().as_os_str())));
    }

    #[test]
    fn a_missing_program_is_not_found() {
        let bin = tempfile::tempdir().unwrap();
        let path = Some(bin.path().as_os_str());
        let err = find_program(OsStr::new("no-such-program-xyz"), path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let err = find_program(bin.path().join("missing").as_os_str(), path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_relative_path_with_folders_is_refused() {
        let err = find_program(OsStr::new("./tool"), Some(OsStr::new("/usr/bin"))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn an_empty_command_is_invalid() {
        let err = spawn_with(&[], None, None, None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    fn make_program(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Starts `touch` directly, with no systemd, and checks that it made the file. The
    /// file name has spaces, quotes and a leading dash, and nothing is interpreted.
    #[test]
    fn a_program_is_started_directly_with_its_arguments_unchanged() {
        let _guard = crate::spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let name = "-a b 'c' \"d\"";
        let target = dir.path().join(name);
        let argv = vec![
            OsString::from("touch"),
            OsString::from("--"),
            target.as_os_str().to_owned(),
        ];
        let path = std::env::var_os("PATH");
        spawn_with(&argv, Some(dir.path()), path.as_deref(), None).unwrap();

        let start = std::time::Instant::now();
        while !target.exists() {
            assert!(start.elapsed().as_secs() < 20, "touch did not run");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn a_missing_working_folder_is_ignored() {
        let _guard = crate::spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("made");
        let argv = vec![OsString::from("touch"), target.as_os_str().to_owned()];
        let gone = dir.path().join("no-such-folder");
        let path = std::env::var_os("PATH");
        spawn_with(&argv, Some(&gone), path.as_deref(), None).unwrap();
        let start = std::time::Instant::now();
        while !target.exists() {
            assert!(start.elapsed().as_secs() < 20, "touch did not run");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
