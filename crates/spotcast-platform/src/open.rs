//! Opening a file or folder, and showing it in the file manager.
//!
//! Only absolute paths are accepted, so a name that starts with a dash can never be read
//! as an option. Error messages never contain the path.
//!
//! `open` waits up to 1.5 seconds for `xdg-open`, and `reveal` can block for a few seconds
//! while the file manager answers. Both must be called off the UI thread.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

pub use crate::open_at::Location;

/// Why a file could not be opened. Each message is a sentence for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    NotAbsolute,
    Missing,
    /// No program to open files was found on this system.
    NoOpener,
    /// The program ran but reported failure.
    Failed,
    /// Not supported on this system yet.
    Unsupported,
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            OpenError::NotAbsolute => "the item has no full path, so it cannot be opened",
            OpenError::Missing => {
                "this item is no longer on disk; rescan the folder or remove it from the index"
            }
            OpenError::NoOpener => {
                "no program to open files was found; install xdg-utils or set a default app"
            }
            OpenError::Failed => "the default app could not open this item",
            OpenError::Unsupported => "opening items is not supported on this system yet",
        })
    }
}

impl std::error::Error for OpenError {}

/// Opens a file or folder in its default app, through `xdg-open`. `xdg-open` is started like
/// any other program (own group, systemd scope when available). If it is still running after
/// 1.5 seconds, it is left alone and counted as opened, so this can take up to 1.5 seconds.
/// Call it off the UI thread.
pub fn open(path: &Path) -> Result<(), OpenError> {
    open_with_env(path, &[])
}

/// `open` with environment changes for the opener, as in `launch::spawn_detached_with_env`.
/// The launcher passes the variables it set itself back to their values at start, so a
/// program opened from it does not inherit them.
pub fn open_with_env(path: &Path, env: &[(OsString, Option<OsString>)]) -> Result<(), OpenError> {
    #[cfg(unix)]
    {
        let path_var = std::env::var_os("PATH");
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
        unix::open_with(path, path_var.as_deref(), runtime_dir.as_deref(), env)
    }
    #[cfg(not(unix))]
    {
        let _ = (path, env);
        Err(OpenError::Unsupported)
    }
}

/// Opens a file at a page (a PDF) or a line (text, Markdown and code), in its default app
/// when that app is one we know how to position. Every other case opens the file exactly as
/// `open_with_env` does, and the file is never opened twice. Numbers outside the valid range
/// are dropped first. Only Linux and the BSDs position the file; other systems just open it.
pub fn open_at_with_env(
    path: &Path,
    location: Location,
    env: &[(OsString, Option<OsString>)],
) -> Result<(), OpenError> {
    let location = location.checked();
    #[cfg(unix)]
    {
        let path_var = std::env::var_os("PATH");
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
        unix::open_at_with(
            path,
            location,
            path_var.as_deref(),
            runtime_dir.as_deref(),
            env,
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (path, location, env);
        Err(OpenError::Unsupported)
    }
}

/// Shows the item selected in the file manager, through the `FileManager1` interface on the
/// session bus. If that fails, the parent folder is opened instead. A link is shown itself,
/// even when its target is gone.
///
/// This can block for up to about three seconds. Callers must run it off their UI thread.
pub fn reveal(path: &Path) -> Result<(), OpenError> {
    reveal_with_env(path, &[])
}

/// `reveal` with environment changes for the programs it starts (see `open_with_env`).
pub fn reveal_with_env(path: &Path, env: &[(OsString, Option<OsString>)]) -> Result<(), OpenError> {
    #[cfg(unix)]
    {
        let path_var = std::env::var_os("PATH");
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
        unix::reveal_with(path, path_var.as_deref(), runtime_dir.as_deref(), env)
    }
    #[cfg(not(unix))]
    {
        let _ = (path, env);
        Err(OpenError::Unsupported)
    }
}

/// A `file://` URI for an absolute path. Every byte outside the unreserved characters and
/// `/` is percent-encoded, so quotes, backslashes and brackets never appear, and the URI is
/// safe inside the text of a GVariant. Works on the raw bytes, so names that are not UTF-8
/// keep their exact bytes.
pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path_bytes(path).iter() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> std::borrow::Cow<'_, [u8]> {
    use std::os::unix::ffi::OsStrExt;
    std::borrow::Cow::Borrowed(path.as_os_str().as_bytes())
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> std::borrow::Cow<'_, [u8]> {
    std::borrow::Cow::Owned(path.to_string_lossy().into_owned().into_bytes())
}

/// Checks that the path is absolute and exists. `open` follows links, so a link whose target
/// is gone counts as missing there. `reveal` looks at the link itself.
#[cfg(unix)]
fn check(path: &Path, follow_links: bool) -> Result<(), OpenError> {
    if !path.is_absolute() {
        return Err(OpenError::NotAbsolute);
    }
    let found = if follow_links {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    found.map(|_| ()).map_err(|_| OpenError::Missing)
}

#[cfg(unix)]
mod unix {
    use std::ffi::{OsStr, OsString};
    use std::path::Path;
    use std::process::{Child, ExitStatus};
    use std::time::{Duration, Instant};

    use super::{Location, OpenError, check, file_uri};
    use crate::open_at;
    use crate::{apps, launch};

    /// The `FileManager1` call. Its timeout is in seconds.
    const GDBUS_TIMEOUT: &str = "3";

    /// How long `open` waits for `xdg-open` to finish. Longer than that, the program is
    /// treated as opened and left running.
    const OPEN_WAIT: Duration = Duration::from_millis(1500);

    pub(super) fn open_with(
        path: &Path,
        path_var: Option<&OsStr>,
        runtime_dir: Option<&OsStr>,
        env: &[(OsString, Option<OsString>)],
    ) -> Result<(), OpenError> {
        check(path, true)?;
        open_item(path.as_os_str(), path_var, runtime_dir, env)
    }

    pub(super) fn reveal_with(
        path: &Path,
        path_var: Option<&OsStr>,
        runtime_dir: Option<&OsStr>,
        env: &[(OsString, Option<OsString>)],
    ) -> Result<(), OpenError> {
        check(path, false)?;
        let mut argv = vec![OsString::from("gdbus")];
        argv.extend(show_items_args(path));
        if run_to_end(&argv, path_var, runtime_dir, env).is_ok() {
            return Ok(());
        }
        // Without a file manager, the parent folder is the next best thing. A path that
        // has no parent is the root, which is opened itself.
        let target = path.parent().unwrap_or(path);
        open_with(target, path_var, runtime_dir, env)
    }

    /// `open_at` for the real system: the desktop entries and `TERMINAL` are the user's own.
    /// Systems other than Linux and the BSDs open the file as before.
    pub(super) fn open_at_with(
        path: &Path,
        location: Location,
        path_var: Option<&OsStr>,
        runtime_dir: Option<&OsStr>,
        env: &[(OsString, Option<OsString>)],
    ) -> Result<(), OpenError> {
        if !desktop_system() || location.is_none() {
            return open_with(path, path_var, runtime_dir, env);
        }
        let apps = apps::Env::system();
        let terminal = std::env::var("TERMINAL").ok();
        let context = open_at::Context {
            path_var,
            runtime_dir,
            env,
            apps: &apps,
            terminal: terminal.as_deref(),
        };
        open_at_in(path, location, &context)
    }

    /// The position flow. The file is checked first, as `open` does. If a program that opens
    /// it at the position is started, it counts as opened when it is still running or exits
    /// with 0 within the wait. Any other outcome opens the file normally, once.
    pub(super) fn open_at_in(
        path: &Path,
        location: Location,
        context: &open_at::Context,
    ) -> Result<(), OpenError> {
        check(path, true)?;
        if !location.is_none()
            && let Some(mut child) = open_at::start_app(path, location, context)
        {
            match wait_briefly(&mut child, OPEN_WAIT) {
                None => {
                    launch::reap(child);
                    return Ok(());
                }
                Some(status) if status.success() => return Ok(()),
                // It failed, so it did not open the file. The normal open below does.
                Some(_) => {}
            }
        }
        open_item(
            path.as_os_str(),
            context.path_var,
            context.runtime_dir,
            context.env,
        )
    }

    /// Whether this system is one where the desktop entries and `xdg-mime` are the norm.
    fn desktop_system() -> bool {
        cfg!(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))
    }

    /// Starts `xdg-open` on one item. Exit 0 within 1.5 seconds is success, another exit
    /// is a failure, and a program still running after that is reaped in the background.
    fn open_item(
        item: &OsStr,
        path_var: Option<&OsStr>,
        runtime_dir: Option<&OsStr>,
        env: &[(OsString, Option<OsString>)],
    ) -> Result<(), OpenError> {
        let argv = [OsString::from("xdg-open"), item.to_owned()];
        let mut child =
            launch::start_with_env(&argv, None, path_var, runtime_dir, env).map_err(start_error)?;
        match wait_briefly(&mut child, OPEN_WAIT) {
            Some(status) if status.success() => Ok(()),
            Some(_) => Err(OpenError::Failed),
            None => {
                launch::reap(child);
                Ok(())
            }
        }
    }

    /// Waits for the child to exit, for at most `limit`. `None` means it is still running.
    fn wait_briefly(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + limit;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Runs the program and waits for it to end. Its stdin, stdout and stderr are empty.
    fn run_to_end(
        argv: &[OsString],
        path_var: Option<&OsStr>,
        runtime_dir: Option<&OsStr>,
        env: &[(OsString, Option<OsString>)],
    ) -> Result<(), OpenError> {
        let mut child =
            launch::start_with_env(argv, None, path_var, runtime_dir, env).map_err(start_error)?;
        let status = child.wait().map_err(|_| OpenError::Failed)?;
        if status.success() {
            Ok(())
        } else {
            Err(OpenError::Failed)
        }
    }

    /// A missing program means there is no opener. Anything else is a failure to start it.
    fn start_error(error: std::io::Error) -> OpenError {
        match error.kind() {
            std::io::ErrorKind::NotFound => OpenError::NoOpener,
            _ => OpenError::Failed,
        }
    }

    /// The `gdbus` arguments that ask the file manager to select `path`, without the program
    /// name. The URI is percent-encoded, so it is safe inside the GVariant text.
    pub(super) fn show_items_args(path: &Path) -> Vec<OsString> {
        let array = format!("['{}']", file_uri(path));
        [
            "call",
            "--timeout",
            GDBUS_TIMEOUT,
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
            array.as_str(),
            "",
        ]
        .iter()
        .map(OsString::from)
        .collect()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use super::*;

    /// Names that have caused trouble: spaces, quotes, a leading dash, a newline, and the
    /// characters a URI or a shell treats specially. The last one is not UTF-8.
    fn tricky_names() -> Vec<OsString> {
        vec![
            OsString::from("plain.txt"),
            OsString::from("with space.txt"),
            OsString::from("it's.txt"),
            OsString::from("say \"hi\".txt"),
            OsString::from("-rf"),
            OsString::from("--help"),
            OsString::from("line\nbreak"),
            OsString::from("100%.txt"),
            OsString::from("a#b?c.txt"),
            OsString::from("[x]\\y{z}"),
            OsString::from("ünïcode 文件.txt"),
            OsStr::from_bytes(b"bad\xffbytes").to_owned(),
        ]
    }

    /// A fake program named `name` in `bin`, with this shell body.
    fn script(bin: &Path, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = bin.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A fake program that appends its arguments, NUL-separated, to a log file, then exits
    /// with `status`.
    fn fake(bin: &Path, name: &str, log: &Path, status: u8) {
        script(
            bin,
            name,
            &format!(
                "for a in \"$@\"; do printf '%s\\0' \"$a\" >> '{}'; done\nexit {status}\n",
                log.display()
            ),
        );
    }

    /// The arguments a fake program logged, one entry each. Empty if it never ran.
    fn args_as_lines(log: &Path) -> Vec<Vec<u8>> {
        let bytes = fs::read(log).unwrap_or_default();
        if bytes.is_empty() {
            return Vec::new();
        }
        let mut parts: Vec<Vec<u8>> = bytes.split(|b| *b == 0).map(<[u8]>::to_vec).collect();
        // Each argument ends in NUL, so the last piece is always empty.
        parts.pop();
        parts
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let log = dir.path().join("log");
        (dir, bin, log)
    }

    fn make_item(root: &Path, name: &OsStr) -> PathBuf {
        let path = root.join(name);
        fs::write(&path, b"x").unwrap();
        path
    }

    #[test]
    fn file_uri_escapes_everything_outside_the_safe_set() {
        let _guard = crate::spawn_guard();
        assert_eq!(
            file_uri(Path::new("/home/u/a b.txt")),
            "file:///home/u/a%20b.txt"
        );
        assert_eq!(
            file_uri(Path::new("/x/100%.txt#?")),
            "file:///x/100%25.txt%23%3F"
        );
        assert_eq!(file_uri(Path::new("/a-._~/b")), "file:///a-._~/b");
    }

    #[test]
    fn file_uri_never_contains_characters_that_break_gvariant_text() {
        let _guard = crate::spawn_guard();
        for name in tricky_names() {
            let path = Path::new("/data").join(&name);
            let uri = file_uri(&path);
            for bad in ['\'', '"', '\\', '[', ']', '\n', ' '] {
                assert!(!uri.contains(bad), "{bad:?} in {uri:?}");
            }
            assert!(uri.starts_with("file:///data/"));
        }
    }

    #[test]
    fn file_uri_keeps_the_exact_bytes_of_a_name_that_is_not_utf8() {
        let _guard = crate::spawn_guard();
        let name = OsStr::from_bytes(b"bad\xffbytes");
        let uri = file_uri(&Path::new("/d").join(name));
        assert_eq!(uri, "file:///d/bad%FFbytes");
    }

    #[test]
    fn show_items_arguments_have_the_exact_shape() {
        let _guard = crate::spawn_guard();
        let args = unix::show_items_args(Path::new("/d/it's \"x\".txt"));
        let text: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(text[0..3], ["call", "--timeout", "3"]);
        assert_eq!(text[9], "org.freedesktop.FileManager1.ShowItems");
        assert_eq!(text[10], "['file:///d/it%27s%20%22x%22.txt']");
        assert_eq!(text[11], "");
        assert_eq!(text.len(), 12);
    }

    #[test]
    fn open_passes_each_tricky_name_as_one_unchanged_argument() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        fake(&bin, "xdg-open", &log, 0);
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();
        let path_var = bin.as_os_str().to_owned();
        for name in tricky_names() {
            let path = make_item(&root, &name);
            let _ = fs::remove_file(&log);
            open_with_path(&path, &path_var).unwrap();
            assert_eq!(
                args_as_lines(&log),
                vec![path.as_os_str().as_bytes().to_vec()]
            );
        }
    }

    fn open_with_path(path: &Path, path_var: &OsStr) -> Result<(), OpenError> {
        unix::open_with(path, Some(path_var), None, &[])
    }

    #[test]
    fn open_refuses_a_relative_path_without_running_anything() {
        let _guard = crate::spawn_guard();
        let (_dir, bin, log) = setup();
        fake(&bin, "xdg-open", &log, 0);
        let err = open_with_path(Path::new("-rf"), bin.as_os_str()).unwrap_err();
        assert_eq!(err, OpenError::NotAbsolute);
        assert!(!log.exists());
    }

    #[test]
    fn open_reports_a_missing_item_without_running_anything() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        fake(&bin, "xdg-open", &log, 0);
        let gone = dir.path().join("gone.txt");
        assert_eq!(
            open_with_path(&gone, bin.as_os_str()).unwrap_err(),
            OpenError::Missing
        );
        assert!(!log.exists());
    }

    #[test]
    fn open_without_xdg_open_says_so() {
        let _guard = crate::spawn_guard();
        let (dir, bin, _log) = setup();
        let path = make_item(dir.path(), OsStr::new("a.txt"));
        assert_eq!(
            open_with_path(&path, bin.as_os_str()).unwrap_err(),
            OpenError::NoOpener
        );
    }

    #[test]
    fn open_reports_a_program_that_fails() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        fake(&bin, "xdg-open", &log, 3);
        let path = make_item(dir.path(), OsStr::new("a.txt"));
        assert_eq!(
            open_with_path(&path, bin.as_os_str()).unwrap_err(),
            OpenError::Failed
        );
    }

    #[test]
    fn reveal_asks_the_file_manager_for_the_item() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        let glog = dir.path().join("glog");
        fake(&bin, "gdbus", &glog, 0);
        fake(&bin, "xdg-open", &log, 0);
        let path = make_item(dir.path(), OsStr::new("it's \"x\" -y.txt"));
        unix::reveal_with(&path, Some(bin.as_os_str()), None, &[]).unwrap();
        let args = args_as_lines(&glog);
        assert_eq!(args.len(), 12);
        assert_eq!(args[11], Vec::<u8>::new());
        let uri = String::from_utf8(args[10].clone()).unwrap();
        assert_eq!(uri, format!("['{}']", file_uri(&path)));
        assert!(
            !log.exists(),
            "xdg-open must not run when the file manager answers"
        );
    }

    #[test]
    fn reveal_opens_the_parent_when_gdbus_fails() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        let glog = dir.path().join("glog");
        fake(&bin, "gdbus", &glog, 1);
        fake(&bin, "xdg-open", &log, 0);
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();
        let path = make_item(&root, OsStr::new("-odd name.txt"));
        unix::reveal_with(&path, Some(bin.as_os_str()), None, &[]).unwrap();
        assert_eq!(
            args_as_lines(&log),
            vec![root.as_os_str().as_bytes().to_vec()]
        );
    }

    #[test]
    fn reveal_opens_the_parent_when_gdbus_is_missing() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        fake(&bin, "xdg-open", &log, 0);
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();
        let path = make_item(&root, OsStr::new("a\"b.txt"));
        unix::reveal_with(&path, Some(bin.as_os_str()), None, &[]).unwrap();
        assert_eq!(
            args_as_lines(&log),
            vec![root.as_os_str().as_bytes().to_vec()]
        );
    }

    #[test]
    fn open_returns_within_a_second_and_a_program_that_keeps_running_is_left_alone() {
        let _guard = crate::spawn_guard();
        let (dir, bin, _log) = setup();
        let pid_file = dir.path().join("pid");
        // `exec` makes the shell's own process id the sleep's, so the pid is the program's.
        script(
            &bin,
            "xdg-open",
            &format!("echo $$ > '{}'\nexec sleep 30\n", pid_file.display()),
        );
        let path = make_item(dir.path(), OsStr::new("a.txt"));
        let started = std::time::Instant::now();
        assert_eq!(open_with_path(&path, bin.as_os_str()), Ok(()));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        let start = std::time::Instant::now();
        while !pid_file.exists() {
            assert!(start.elapsed().as_secs() < 20, "the fake never started");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();
        assert!(
            Path::new(&format!("/proc/{pid}")).exists(),
            "it should still run"
        );
        // End the test's own fake program, by its process id.
        let status = std::process::Command::new("kill")
            .arg(&pid)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn open_reports_a_program_that_exits_with_an_error_quickly() {
        let _guard = crate::spawn_guard();
        let (dir, bin, _log) = setup();
        script(&bin, "xdg-open", "exit 3\n");
        let path = make_item(dir.path(), OsStr::new("a.txt"));
        assert_eq!(
            open_with_path(&path, bin.as_os_str()),
            Err(OpenError::Failed)
        );
    }

    #[test]
    fn open_follows_a_link_and_so_reports_a_link_to_nothing_as_missing() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        fake(&bin, "xdg-open", &log, 0);
        let link = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("gone.txt"), &link).unwrap();
        assert_eq!(
            open_with_path(&link, bin.as_os_str()),
            Err(OpenError::Missing)
        );
        assert!(!log.exists());
    }

    #[test]
    fn reveal_shows_a_link_whose_target_is_gone() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        let glog = dir.path().join("glog");
        fake(&bin, "gdbus", &glog, 0);
        fake(&bin, "xdg-open", &log, 0);
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();
        let link = root.join("link -x");
        std::os::unix::fs::symlink(root.join("gone.txt"), &link).unwrap();
        unix::reveal_with(&link, Some(bin.as_os_str()), None, &[]).unwrap();
        let args = args_as_lines(&glog);
        assert_eq!(args[10], format!("['{}']", file_uri(&link)).into_bytes());
        assert!(!log.exists());
    }

    #[test]
    fn reveal_of_a_link_falls_back_to_the_parent_folder_when_gdbus_fails() {
        let _guard = crate::spawn_guard();
        let (dir, bin, log) = setup();
        let glog = dir.path().join("glog");
        fake(&bin, "gdbus", &glog, 1);
        fake(&bin, "xdg-open", &log, 0);
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();
        let link = root.join("dangling");
        std::os::unix::fs::symlink(root.join("gone.txt"), &link).unwrap();
        unix::reveal_with(&link, Some(bin.as_os_str()), None, &[]).unwrap();
        assert_eq!(
            args_as_lines(&log),
            vec![root.as_os_str().as_bytes().to_vec()]
        );
    }
}

#[cfg(all(test, unix))]
mod env_tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::unix;

    /// The environment changes reach the program that opens the file, on the opener and on
    /// the fallback path. A fake `xdg-open` writes the probe variable it sees to a log.
    #[test]
    fn open_passes_the_environment_changes_to_the_opener() {
        let _guard = crate::spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let log = dir.path().join("probe");
        let script = bin.join("xdg-open");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s' \"${{SPOTCAST_PROBE-unset}}\" > '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let file = dir.path().join("video.mkv");
        fs::write(&file, b"x").unwrap();
        let path_var = bin.as_os_str().to_owned();
        let changes = [(
            OsString::from("SPOTCAST_PROBE"),
            Some(OsString::from("from-the-launcher")),
        )];
        unix::open_with(&file, Some(&path_var), None, &changes).unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "from-the-launcher");

        let removed = [(OsString::from("SPOTCAST_PROBE"), None)];
        fs::remove_file(&log).ok();
        unix::open_with(&file, Some(&path_var), None, &removed).unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "unset");
    }
}

/// Opening at a page or line. Fake programs sit in a temporary PATH, and fake desktop entries
/// in a temporary folder, so no real app runs. Each fallback test checks that the file is
/// opened exactly once, by the normal opener.
#[cfg(all(test, unix))]
mod position_tests {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use super::Location;
    use super::unix::open_at_in;
    use crate::apps;
    use crate::open_at::Context;

    struct Fixture {
        _dir: tempfile::TempDir,
        bin: PathBuf,
        apps_dir: PathBuf,
        data: PathBuf,
        /// Invocations of the fake `xdg-open`, the normal opener.
        open_log: PathBuf,
        /// Invocations of the fake `xdg-mime`.
        mime_log: PathBuf,
    }

    fn write_script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The file that counts the runs of a fake whose arguments go to `log`: one line per run.
    fn counter(log: &Path) -> PathBuf {
        PathBuf::from(format!("{}.runs", log.display()))
    }

    /// A fake program that counts its run, logs its arguments NUL-separated, and exits with
    /// `status`.
    fn program(bin: &Path, name: &str, log: &Path, status: u8) {
        write_script(
            &bin.join(name),
            &format!(
                "echo r >> '{}'\nfor a in \"$@\"; do printf '%s\\0' \"$a\" >> '{}'; done\nexit {status}\n",
                counter(log).display(),
                log.display()
            ),
        );
    }

    /// The arguments a fake logged, one entry each. Empty if it never ran.
    fn logged(log: &Path) -> Vec<Vec<u8>> {
        let bytes = fs::read(log).unwrap_or_default();
        let mut parts: Vec<Vec<u8>> = bytes.split(|b| *b == 0).map(<[u8]>::to_vec).collect();
        parts.pop();
        parts
    }

    /// How many times a fake ran.
    fn runs(log: &Path) -> usize {
        fs::read(counter(log))
            .map(|b| b.iter().filter(|c| **c == b'\n').count())
            .unwrap_or(0)
    }

    /// A fixture for a file of type `mime` whose default app is `desktop_id`, with the desktop
    /// entry's `Exec` line `exec`. `xdg_mime_body` is the body of the fake `xdg-mime`.
    fn fixture(name: &[u8], mime: &str, desktop_id: &str, exec: &str) -> (Fixture, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let apps_dir = dir.path().join("apps");
        let data = dir.path().join("data");
        for folder in [&bin, &apps_dir, &data] {
            fs::create_dir_all(folder).unwrap();
        }
        let open_log = dir.path().join("open.log");
        let mime_log = dir.path().join("mime.log");
        write_script(
            &bin.join("xdg-mime"),
            &format!(
                "echo q >> '{}'\ncase \"$2\" in\nfiletype) echo '{mime}' ;;\ndefault) echo '{desktop_id}' ;;\nesac\n",
                counter(&mime_log).display()
            ),
        );
        program(&bin, "xdg-open", &open_log, 0);
        fs::write(
            apps_dir.join(desktop_id),
            format!("[Desktop Entry]\nType=Application\nName=Test\nExec={exec}\n"),
        )
        .unwrap();
        let file = data.join(OsStr::from_bytes(name));
        fs::write(&file, b"x").unwrap();
        let fixture = Fixture {
            _dir: dir,
            bin,
            apps_dir,
            data,
            open_log,
            mime_log,
        };
        (fixture, file)
    }

    /// Opens `file` at `location` with the fixture's folders. `terminal` is `TERMINAL`.
    fn open_at(
        f: &Fixture,
        file: &Path,
        location: Location,
        terminal: Option<&str>,
    ) -> Result<(), super::OpenError> {
        let apps_env = apps::Env {
            dirs: vec![f.apps_dir.clone()],
            ..Default::default()
        };
        let context = Context {
            path_var: Some(f.bin.as_os_str()),
            runtime_dir: None,
            env: &[],
            apps: &apps_env,
            terminal,
        };
        open_at_in(file, location, &context)
    }

    fn page(n: u32) -> Location {
        Location {
            page: Some(n),
            line: None,
        }
    }

    fn line(n: u32) -> Location {
        Location {
            page: None,
            line: Some(n),
        }
    }

    fn texts(list: &[Vec<u8>]) -> Vec<String> {
        list.iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect()
    }

    const PDF: &str = "application/pdf";
    const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

    #[test]
    fn evince_is_started_with_its_page_index() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"paper.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        program(&f.bin, "evince", &f.open_log, 0);
        open_at(&f, &file, page(3), None).unwrap();
        assert_eq!(
            texts(&logged(&f.open_log)),
            ["--page-index=3", "--", file.to_str().unwrap()]
        );
    }

    #[test]
    fn zathura_is_started_with_its_page_flag() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"paper.pdf", PDF, "org.pwmt.zathura.desktop", "zathura %U");
        program(&f.bin, "zathura", &f.open_log, 0);
        open_at(&f, &file, page(7), None).unwrap();
        assert_eq!(
            texts(&logged(&f.open_log)),
            ["-P", "7", file.to_str().unwrap()]
        );
    }

    #[test]
    fn vs_code_is_started_with_goto_and_the_line() {
        let _guard = crate::spawn_guard();
        let name = b"it's \"a\" 100%#x y\xffz.rs";
        let (f, file) = fixture(
            name,
            "text/x-rustsrc",
            "com.microsoft.VSCode.desktop",
            "code %F",
        );
        program(&f.bin, "code", &f.open_log, 0);
        open_at(&f, &file, line(42), None).unwrap();
        let mut target = file.as_os_str().as_bytes().to_vec();
        target.extend_from_slice(b":42");
        assert_eq!(logged(&f.open_log), vec![b"--goto".to_vec(), target]);
    }

    #[test]
    fn a_name_with_a_colon_is_not_given_to_code() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a:12", "text/plain", "code.desktop", "code %F");
        program(&f.bin, "code", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, line(3), None).unwrap();
        assert_eq!(runs(&f.open_log), 1, "only the normal opener ran");
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
    }

    #[test]
    fn neovim_runs_in_the_terminal_with_plus_line() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"notes.md", "text/markdown", "nvim.desktop", "nvim %F");
        let term_log = f.open_log.with_file_name("term.log");
        program(&f.bin, "nvim", &f.open_log, 0);
        program(&f.bin, "xterm", &term_log, 0);
        open_at(&f, &file, line(7), None).unwrap();
        assert_eq!(
            texts(&logged(&term_log)),
            ["-e", "nvim", "+7", "--", file.to_str().unwrap()]
        );
        assert_eq!(
            runs(&f.open_log),
            0,
            "nvim is not started outside the terminal"
        );
    }

    #[test]
    fn vim_runs_in_the_terminal_with_plus_line() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"main.c", "text/x-csrc", "vim.desktop", "vim %F");
        let term_log = f.open_log.with_file_name("term.log");
        program(&f.bin, "vim", &f.open_log, 0);
        program(&f.bin, "xterm", &term_log, 0);
        open_at(&f, &file, line(2), Some("xterm")).unwrap();
        assert_eq!(
            texts(&logged(&term_log)),
            ["-e", "vim", "+2", "--", file.to_str().unwrap()]
        );
    }

    #[test]
    fn a_pptx_ignores_the_page_and_opens_normally() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"deck.pptx", PPTX, "org.gnome.Evince.desktop", "evince %U");
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(4), None).unwrap();
        assert_eq!(runs(&f.open_log), 1);
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
    }

    #[test]
    fn a_page_is_ignored_for_text_and_a_line_for_a_pdf() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.txt", "text/plain", "nvim.desktop", "nvim %F");
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(2), None).unwrap();
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
        let (g, pdf) = fixture(b"a.pdf", PDF, "evince.desktop", "evince %U");
        program(&g.bin, "xdg-open", &g.open_log, 0);
        open_at(&g, &pdf, line(2), None).unwrap();
        assert_eq!(runs(&g.open_log), 1);
    }

    /// The fallbacks: each one opens the file with the normal opener, once, and starts no
    /// editor.
    #[test]
    fn an_unknown_app_opens_the_file_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "other.desktop", "other %U");
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(1), None).unwrap();
        assert_eq!(runs(&f.open_log), 1);
    }

    #[test]
    fn a_missing_program_opens_the_file_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(1), None).unwrap();
        assert_eq!(runs(&f.open_log), 1);
    }

    #[test]
    fn a_desktop_entry_that_runs_something_else_opens_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(
            b"a.pdf",
            PDF,
            "org.gnome.Evince.desktop",
            "flatpak run org.gnome.Evince %U",
        );
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "flatpak", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(1), None).unwrap();
        assert_eq!(runs(&f.open_log), 1);
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
    }

    #[test]
    fn no_terminal_for_a_terminal_editor_opens_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.md", "text/markdown", "nvim.desktop", "nvim %F");
        program(&f.bin, "nvim", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, line(1), None).unwrap();
        assert_eq!(runs(&f.open_log), 1);
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
    }

    #[test]
    fn an_editor_that_exits_with_an_error_opens_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        program(&f.bin, "evince", &f.open_log, 3);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(1), None).unwrap();
        // One run of evince (it failed) and one of the normal opener. Never two of evince.
        let lines = texts(&logged(&f.open_log));
        assert_eq!(
            lines
                .iter()
                .filter(|a| a.starts_with("--page-index"))
                .count(),
            1
        );
        assert_eq!(lines.last().map(String::as_str), file.to_str());
        assert_eq!(runs(&f.open_log), 2);
    }

    #[test]
    fn an_editor_that_exits_with_0_counts_as_opened_and_is_not_repeated() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(1), None).unwrap();
        assert_eq!(runs(&f.open_log), 1, "only evince ran");
        assert_eq!(
            texts(&logged(&f.open_log)),
            ["--page-index=1", "--", file.to_str().unwrap()]
        );
    }

    #[test]
    fn an_editor_still_running_counts_as_opened_and_is_not_repeated() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        let pid_file = f.data.join("pid");
        write_script(
            &f.bin.join("evince"),
            &format!("echo $$ > '{}'\nexec sleep 30\n", pid_file.display()),
        );
        program(&f.bin, "xdg-open", &f.open_log, 0);
        let started = Instant::now();
        open_at(&f, &file, page(1), None).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(runs(&f.open_log), 0, "the normal opener must not run");
        let pid = {
            let until = Instant::now();
            loop {
                if let Ok(text) = fs::read_to_string(&pid_file) {
                    break text.trim().to_string();
                }
                assert!(
                    until.elapsed() < Duration::from_secs(20),
                    "evince never started"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        std::process::Command::new("kill")
            .arg(&pid)
            .status()
            .unwrap();
    }

    #[test]
    fn a_slow_xdg_mime_is_killed_and_the_file_opens_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        write_script(&f.bin.join("xdg-mime"), "exec sleep 30\n");
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        let started = Instant::now();
        open_at(&f, &file, page(1), None).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(runs(&f.open_log), 1);
        assert_eq!(runs(&f.mime_log), 0, "the fake xdg-mime never ran");
    }

    #[test]
    fn a_hanging_default_query_is_killed_and_the_file_opens_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        write_script(
            &f.bin.join("xdg-mime"),
            "case \"$2\" in\nfiletype) echo application/pdf ;;\ndefault) exec sleep 30 ;;\nesac\n",
        );
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        let started = Instant::now();
        open_at(&f, &file, page(1), None).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(runs(&f.open_log), 1);
    }

    #[test]
    fn zero_or_a_huge_position_opens_normally_without_asking_anything() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        for bad in [0, crate::open_at::MAX_POSITION + 1] {
            let checked = Location {
                page: Some(bad),
                line: None,
            }
            .checked();
            open_at(&f, &file, checked, None).unwrap();
        }
        assert_eq!(runs(&f.open_log), 2);
        assert_eq!(runs(&f.mime_log), 0, "no position, so no query");
    }

    #[test]
    fn the_environment_changes_reach_the_editor() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        let probe = f.data.join("probe");
        write_script(
            &f.bin.join("evince"),
            &format!(
                "printf '%s' \"${{SPOTCAST_PROBE-unset}}\" > '{}'\n",
                probe.display()
            ),
        );
        let apps_env = apps::Env {
            dirs: vec![f.apps_dir.clone()],
            ..Default::default()
        };
        let changes = [(
            OsString::from("SPOTCAST_PROBE"),
            Some(OsString::from("from-launcher")),
        )];
        let context = Context {
            path_var: Some(f.bin.as_os_str()),
            runtime_dir: None,
            env: &changes,
            apps: &apps_env,
            terminal: None,
        };
        open_at_in(&file, page(1), &context).unwrap();
        assert_eq!(fs::read_to_string(&probe).unwrap(), "from-launcher");
    }

    /// The `Exec` of a desktop entry decides what runs. Field codes are allowed; any other
    /// argument would be dropped silently, so the file opens normally instead.
    #[test]
    fn an_exec_with_its_own_arguments_opens_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(
            b"a.pdf",
            PDF,
            "org.gnome.Evince.desktop",
            "evince --some-flag %U",
        );
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(1), None).unwrap();
        assert_eq!(runs(&f.open_log), 1);
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
    }

    #[test]
    fn an_exec_that_starts_with_a_wrapper_opens_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(
            b"a.pdf",
            PDF,
            "org.gnome.Evince.desktop",
            "env X=1 evince %U",
        );
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "env", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(1), None).unwrap();
        assert_eq!(runs(&f.open_log), 1);
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
    }

    /// An absolute `Exec` path is the program that runs, even when another program of the same
    /// name is first on PATH.
    #[test]
    fn an_absolute_exec_path_is_the_program_started() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        let other_bin = f.data.join("other-bin");
        fs::create_dir_all(&other_bin).unwrap();
        let wrong_log = f.data.join("wrong.log");
        program(&other_bin, "evince", &wrong_log, 0);
        program(&f.bin, "evince", &f.open_log, 0);
        fs::write(
            f.apps_dir.join("org.gnome.Evince.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nName=Test\nExec={} %U\n",
                f.bin.join("evince").display()
            ),
        )
        .unwrap();
        // The PATH the query uses lists the other program first; the entry's own program wins.
        let apps_env = apps::Env {
            dirs: vec![f.apps_dir.clone()],
            ..Default::default()
        };
        let path = std::env::join_paths([&other_bin, &f.bin]).unwrap();
        let context = Context {
            path_var: Some(path.as_os_str()),
            runtime_dir: None,
            env: &[],
            apps: &apps_env,
            terminal: None,
        };
        open_at_in(&file, page(1), &context).unwrap();
        assert_eq!(runs(&f.open_log), 1);
        assert_eq!(runs(&wrong_log), 0);
    }

    /// The `xdg-mime` queries get the caller's environment changes, as the program does.
    #[test]
    fn the_queries_see_the_environment_changes() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        write_script(
            &f.bin.join("xdg-mime"),
            &format!(
                "echo q >> '{}'\n[ \"${{SPOTCAST_PROBE-}}\" = from-launcher ] || exit 1\ncase \"$2\" in\nfiletype) echo application/pdf ;;\ndefault) echo org.gnome.Evince.desktop ;;\nesac\n",
                counter(&f.mime_log).display()
            ),
        );
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        let apps_env = apps::Env {
            dirs: vec![f.apps_dir.clone()],
            ..Default::default()
        };
        let changes = [(
            OsString::from("SPOTCAST_PROBE"),
            Some(OsString::from("from-launcher")),
        )];
        let context = Context {
            path_var: Some(f.bin.as_os_str()),
            runtime_dir: None,
            env: &changes,
            apps: &apps_env,
            terminal: None,
        };
        open_at_in(&file, page(1), &context).unwrap();
        assert_eq!(
            runs(&f.open_log),
            1,
            "evince ran at the page: the queries saw the change"
        );
        assert!(texts(&logged(&f.open_log)).contains(&"--page-index=1".to_string()));
        // Without the change, the query fails and the file opens normally, once.
        open_at(&f, &file, page(1), None).unwrap();
        assert_eq!(runs(&f.open_log), 2);
        assert_eq!(
            texts(&logged(&f.open_log)).last().map(String::as_str),
            file.to_str()
        );
    }

    /// A query whose child keeps the output pipe open must not hold the file: the deadline covers
    /// the read as well.
    #[test]
    fn a_child_that_keeps_the_query_pipe_open_cannot_hold_the_file() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        write_script(
            &f.bin.join("xdg-mime"),
            "sleep 5 &\necho application/pdf\nexit 0\n",
        );
        program(&f.bin, "evince", &f.open_log, 0);
        program(&f.bin, "xdg-open", &f.open_log, 0);
        let started = Instant::now();
        open_at(&f, &file, page(1), None).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(runs(&f.open_log), 1);
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
    }

    /// A program that cannot be executed (no valid format) is a failure to start: exactly one
    /// normal open follows, and the broken program is not counted as opened.
    #[test]
    fn a_program_with_no_valid_format_opens_normally_once() {
        let _guard = crate::spawn_guard();
        let (f, file) = fixture(b"a.pdf", PDF, "org.gnome.Evince.desktop", "evince %U");
        write_script(&f.bin.join("evince"), "");
        fs::write(f.bin.join("evince"), b"\x7fELF broken\n").unwrap();
        fs::set_permissions(f.bin.join("evince"), fs::Permissions::from_mode(0o755)).unwrap();
        program(&f.bin, "xdg-open", &f.open_log, 0);
        open_at(&f, &file, page(1), None).unwrap();
        assert_eq!(
            runs(&f.open_log),
            1,
            "only the normal opener counted as a run"
        );
        assert_eq!(texts(&logged(&f.open_log)), [file.to_str().unwrap()]);
    }
}
