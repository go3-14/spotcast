//! Opening a file or folder, and showing it in the file manager.
//!
//! Only absolute paths are accepted, so a name that starts with a dash can never be read
//! as an option. Error messages never contain the path.
//!
//! `reveal` can block for a few seconds while the file manager answers. Call it off the
//! UI thread.

use std::fmt;
use std::path::Path;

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

/// Opens a file or folder in its default app, through `xdg-open`.
pub fn open(path: &Path) -> Result<(), OpenError> {
    #[cfg(unix)]
    {
        let path_var = std::env::var_os("PATH");
        unix::open_with(path, path_var.as_deref())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(OpenError::Unsupported)
    }
}

/// Shows the item selected in the file manager, through the `FileManager1` interface on the
/// session bus. If that fails, the parent folder is opened instead.
///
/// This can block for up to about three seconds. Callers must run it off their UI thread.
pub fn reveal(path: &Path) -> Result<(), OpenError> {
    #[cfg(unix)]
    {
        let path_var = std::env::var_os("PATH");
        unix::reveal_with(path, path_var.as_deref())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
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

/// Checks that the path is absolute and exists. Shared by open and reveal.
#[cfg(unix)]
fn check(path: &Path) -> Result<(), OpenError> {
    if !path.is_absolute() {
        return Err(OpenError::NotAbsolute);
    }
    std::fs::metadata(path).map_err(|_| OpenError::Missing)?;
    Ok(())
}

#[cfg(unix)]
mod unix {
    use std::ffi::{OsStr, OsString};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::{OpenError, check, file_uri};
    use crate::launch::find_program;

    /// The `FileManager1` call. Its timeout is in seconds.
    const GDBUS_TIMEOUT: &str = "3";

    pub(super) fn open_with(path: &Path, path_var: Option<&OsStr>) -> Result<(), OpenError> {
        check(path)?;
        let program = find_opener(path_var, "xdg-open")?;
        run(&program, &[path.as_os_str().to_owned()])
    }

    pub(super) fn reveal_with(path: &Path, path_var: Option<&OsStr>) -> Result<(), OpenError> {
        check(path)?;
        let shown = match find_opener(path_var, "gdbus") {
            Ok(program) => run(&program, &show_items_args(path)).is_ok(),
            Err(_) => false,
        };
        if shown {
            return Ok(());
        }
        // Without a file manager, the parent folder is the next best thing. A path that
        // has no parent is the root, which is opened itself.
        let target = path.parent().unwrap_or(path);
        open_with(target, path_var)
    }

    /// The `gdbus` arguments that ask the file manager to select `path`. The URI is
    /// percent-encoded, so it is safe inside the GVariant text.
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

    fn find_opener(path_var: Option<&OsStr>, name: &str) -> Result<PathBuf, OpenError> {
        find_program(OsStr::new(name), path_var).map_err(|_| OpenError::NoOpener)
    }

    /// Runs the program and waits for it, with no terminal input or output.
    fn run(program: &Path, args: &[OsString]) -> Result<(), OpenError> {
        let status = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| OpenError::Failed)?;
        if status.success() {
            Ok(())
        } else {
            Err(OpenError::Failed)
        }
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

    /// A fake program in `bin` that appends its arguments, NUL-separated, to a log file.
    /// Its exit status is `status`.
    fn fake(bin: &Path, name: &str, log: &Path, status: u8) {
        use std::os::unix::fs::PermissionsExt;
        let script = format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\" >> '{}'; done\nexit {status}\n",
            log.display()
        );
        let path = bin.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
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
        unix::open_with(path, Some(path_var))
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
        unix::reveal_with(&path, Some(bin.as_os_str())).unwrap();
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
        unix::reveal_with(&path, Some(bin.as_os_str())).unwrap();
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
        unix::reveal_with(&path, Some(bin.as_os_str())).unwrap();
        assert_eq!(
            args_as_lines(&log),
            vec![root.as_os_str().as_bytes().to_vec()]
        );
    }
}
