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
#[cfg(unix)]
use std::process::Child;

/// Starts `argv[0]` with the other items as its arguments, and returns without waiting for
/// it. `argv[0]` must be an absolute path to a program, or a program name found on `PATH`.
/// A missing program is an error, not a silent failure.
pub fn spawn_detached(argv: &[OsString], working_dir: Option<&Path>) -> io::Result<()> {
    spawn_detached_with_env(argv, working_dir, &[])
}

/// `spawn_detached` with some environment variables changed for the program only. Each
/// entry sets the variable to the value, or removes it when the value is `None`. The
/// program's own environment is otherwise the one of this process.
pub fn spawn_detached_with_env(
    argv: &[OsString],
    working_dir: Option<&Path>,
    env: &[(OsString, Option<OsString>)],
) -> io::Result<()> {
    #[cfg(unix)]
    {
        let path_var = std::env::var_os("PATH");
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
        let child = start_with_env(
            argv,
            working_dir,
            path_var.as_deref(),
            runtime_dir.as_deref(),
            env,
        )?;
        reap(child);
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (argv, working_dir, env);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "starting programs in the background is not supported on this system yet",
        ))
    }
}

/// Whether a program of this name is on the search path of this process. Only the name is
/// checked: a name with folders in it is never on the path.
pub fn on_path(name: &str) -> bool {
    #[cfg(unix)]
    {
        let path_var = std::env::var_os("PATH");
        find_program(OsStr::new(name), path_var.as_deref()).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        false
    }
}

/// The words that run a program in a terminal, before the program and its arguments. The
/// first terminal found wins, in this order: `xdg-terminal-exec` on the search path, then
/// the program named by `$TERMINAL`, then the common ones. `has` says whether a program
/// is on the search path. Returns `None` when there is none.
pub fn terminal_prefix(
    terminal_var: Option<&str>,
    has: impl Fn(&str) -> bool,
) -> Option<Vec<String>> {
    if has("xdg-terminal-exec") {
        return Some(vec!["xdg-terminal-exec".to_string()]);
    }
    // `$TERMINAL` names one program, or gives its absolute path. A bare name with spaces is
    // not a program name, so it is skipped. A known terminal gets its own argument, others `-e`.
    if let Some(program) = terminal_var.map(str::trim).filter(|v| !v.is_empty())
        && (Path::new(program).is_absolute() || !program.contains(char::is_whitespace))
        && has(program)
    {
        let file_name = Path::new(program)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(program);
        let args = execute_args(file_name).unwrap_or(&["-e"]);
        let mut words = vec![program.to_string()];
        words.extend(args.iter().map(|a| (*a).to_string()));
        return Some(words);
    }
    for (name, flag) in TERMINALS {
        if has(name) {
            let mut words = vec![(*name).to_string()];
            words.extend(flag.iter().map(|f| (*f).to_string()));
            return Some(words);
        }
    }
    None
}

/// The terminal programs we know, each with the argument that comes before the command.
/// `kitty` takes the command straight after its name.
const TERMINALS: &[(&str, &[&str])] = &[
    ("foot", &["-e"]),
    ("alacritty", &["-e"]),
    ("ghostty", &["-e"]),
    ("kitty", &[]),
    ("konsole", &["-e"]),
    ("gnome-terminal", &["--"]),
    ("xterm", &["-e"]),
];

/// The argument of a known terminal that comes before the command, if it is one we know.
fn execute_args(name: &str) -> Option<&'static [&'static str]> {
    TERMINALS
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, args)| *args)
}

/// The full command that runs `argv` in a terminal: the terminal's words, then `argv`
/// unchanged, one argument each.
pub fn in_terminal(prefix: &[String], argv: &[OsString]) -> Vec<OsString> {
    prefix
        .iter()
        .map(OsString::from)
        .chain(argv.iter().cloned())
        .collect()
}

/// Starts the program and returns its child process. Callers either wait for it briefly and
/// then `reap` it, or let it run. The search path, runtime folder and environment changes are
/// parameters, so tests choose them and never touch the real systemd. The changes are applied
/// as in `spawn_detached_with_env`.
#[cfg(unix)]
pub(crate) fn start_with_env(
    argv: &[OsString],
    working_dir: Option<&Path>,
    path_var: Option<&OsStr>,
    runtime_dir: Option<&OsStr>,
    env: &[(OsString, Option<OsString>)],
) -> io::Result<Child> {
    start_with_output(
        argv,
        working_dir,
        path_var,
        runtime_dir,
        env,
        std::process::Stdio::null(),
    )
}

/// `start_with_env` with the program's standard output set to `stdout`. A short query reads
/// it with `Stdio::piped()`.
#[cfg(unix)]
pub(crate) fn start_with_output(
    argv: &[OsString],
    working_dir: Option<&Path>,
    path_var: Option<&OsStr>,
    runtime_dir: Option<&OsStr>,
    env: &[(OsString, Option<OsString>)],
    stdout: std::process::Stdio,
) -> io::Result<Child> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let Some((name, rest)) = argv.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "there is no program to start",
        ));
    };
    let program = find_program(name, path_var)?;
    let wrapper = systemd_run(runtime_dir, path_var);
    let words = command_words(&program, rest, wrapper.as_deref());

    let mut command = Command::new(&words[0]);
    command
        .args(&words[1..])
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        // Its own process group, so a signal sent to ours does not reach it.
        .process_group(0);
    for (name, value) in env {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    // Inside an AppImage the runtime's own variables are removed for the program, so it does
    // not think it is inside the AppImage. Outside one this changes nothing.
    crate::appimage::restore_env(&mut command);
    if let Some(dir) = working_dir.filter(|dir| dir.is_dir()) {
        command.current_dir(dir);
    }
    command.spawn()
}

/// Waits on the child on a small thread, so it never becomes a zombie.
#[cfg(unix)]
pub(crate) fn reap(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// The full command to run, first word included. With `wrapper` (the `systemd-run` program)
/// the program runs inside a user scope, so it is not part of Spotcast's own unit.
#[cfg(unix)]
pub(crate) fn command_words(
    program: &Path,
    args: &[OsString],
    wrapper: Option<&Path>,
) -> Vec<OsString> {
    let mut words: Vec<OsString> = Vec::new();
    if let Some(systemd_run) = wrapper {
        words.push(systemd_run.as_os_str().to_owned());
        for word in [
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

/// The `systemd-run` program to wrap a command with, if the user has a systemd session. The
/// session is present when its socket is in the runtime folder. The program is looked up
/// on the given search path, so it is always an absolute path.
#[cfg(unix)]
pub(crate) fn systemd_run(
    runtime_dir: Option<&OsStr>,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    let runtime = runtime_dir?;
    if !Path::new(runtime).join("systemd").join("private").exists() {
        return None;
    }
    find_program(OsStr::new("systemd-run"), path_var).ok()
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
            command_words(Path::new("/usr/bin/touch"), &args, None),
            words(&["/usr/bin/touch", "--", "-x", "a b", "'q'", "\"d\""])
        );
    }

    #[test]
    fn a_systemd_command_runs_inside_an_app_scope() {
        let args = words(&["-x"]);
        assert_eq!(
            command_words(
                Path::new("/usr/bin/touch"),
                &args,
                Some(Path::new("/usr/bin/systemd-run"))
            ),
            words(&[
                "/usr/bin/systemd-run",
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
        let runtime = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let no_session = Some(runtime.path().as_os_str());
        let path = Some(bin.path().as_os_str());
        assert_eq!(systemd_run(None, None), None);
        assert_eq!(systemd_run(no_session, path), None);

        std::fs::create_dir_all(runtime.path().join("systemd").join("private")).unwrap();
        assert_eq!(systemd_run(no_session, path), None);

        make_program(&bin.path().join("systemd-run"), "exit 0\n");
        assert_eq!(
            systemd_run(no_session, path),
            Some(bin.path().join("systemd-run"))
        );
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
        let err = start_with_env(&[], None, None, None, &[]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    fn make_program(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn wait_for_file(path: &Path) {
        let start = std::time::Instant::now();
        while !path.exists() {
            assert!(
                start.elapsed().as_secs() < 20,
                "{} never appeared",
                path.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Starts `touch` directly, with no systemd, and checks that it made the file. The
    /// file name has spaces, quotes and a leading dash, and nothing is interpreted.
    #[test]
    fn a_program_is_started_directly_with_its_arguments_unchanged() {
        let _guard = crate::spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("-a b 'c' \"d\"");
        let argv = vec![
            OsString::from("touch"),
            OsString::from("--"),
            target.as_os_str().to_owned(),
        ];
        let path = std::env::var_os("PATH");
        let child = start_with_env(&argv, Some(dir.path()), path.as_deref(), None, &[]).unwrap();
        reap(child);
        wait_for_file(&target);
    }

    #[test]
    fn a_missing_working_folder_is_ignored() {
        let _guard = crate::spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("made");
        let argv = vec![OsString::from("touch"), target.as_os_str().to_owned()];
        let gone = dir.path().join("no-such-folder");
        let path = std::env::var_os("PATH");
        let child = start_with_env(&argv, Some(&gone), path.as_deref(), None, &[]).unwrap();
        reap(child);
        wait_for_file(&target);
    }

    /// With a systemd session, the command goes through `systemd-run` with the exact words
    /// expected. The fake `systemd-run` logs its arguments, so nothing real is started.
    #[test]
    fn with_a_systemd_session_the_program_runs_through_systemd_run() {
        use std::os::unix::ffi::OsStrExt;
        let _guard = crate::spawn_guard();
        let bin = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(runtime.path().join("systemd").join("private")).unwrap();
        let log = bin.path().join("log");
        make_program(
            &bin.path().join("systemd-run"),
            &format!(
                "for a in \"$@\"; do printf '%s\\0' \"$a\" >> '{}'; done\n",
                log.display()
            ),
        );
        make_program(&bin.path().join("tool"), "exit 0\n");

        let argv = vec![
            OsString::from("tool"),
            OsString::from("it's \"x\" -y"),
            OsString::from("line\nbreak"),
        ];
        let path = Some(bin.path().as_os_str());
        let child =
            start_with_env(&argv, None, path, Some(runtime.path().as_os_str()), &[]).unwrap();
        reap(child);
        wait_for_file(&log);
        // Wait until the fake has written everything: the last argument is written last.
        let start_time = std::time::Instant::now();
        loop {
            let bytes = std::fs::read(&log).unwrap();
            if bytes.ends_with(b"line\nbreak\0") || start_time.elapsed().as_secs() > 20 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let bytes = std::fs::read(&log).unwrap();
        let logged: Vec<&[u8]> = bytes
            .split(|b| *b == 0)
            .filter(|part| !part.is_empty())
            .collect();
        let tool = bin.path().join("tool");
        let expected: Vec<&[u8]> = vec![
            b"--user",
            b"--scope",
            b"--collect",
            b"--quiet",
            b"--slice=app.slice",
            b"--",
            tool.as_os_str().as_bytes(),
            b"it's \"x\" -y",
            b"line\nbreak",
        ];
        assert_eq!(logged, expected);
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::*;

    /// A search path that has exactly the given programs.
    fn only(programs: &'static [&'static str]) -> impl Fn(&str) -> bool {
        move |name| programs.contains(&name)
    }

    fn words(list: &[&str]) -> Option<Vec<String>> {
        Some(list.iter().map(|w| (*w).to_string()).collect())
    }

    #[test]
    fn xdg_terminal_exec_is_preferred_to_everything() {
        let has = only(&["xdg-terminal-exec", "foot", "xterm"]);
        assert_eq!(
            terminal_prefix(Some("xterm"), has),
            words(&["xdg-terminal-exec"])
        );
    }

    #[test]
    fn the_terminal_variable_comes_before_the_known_terminals() {
        let has = only(&["foot", "mything"]);
        assert_eq!(
            terminal_prefix(Some("mything"), &has),
            words(&["mything", "-e"])
        );
        assert_eq!(
            terminal_prefix(Some("missing"), &has),
            words(&["foot", "-e"])
        );
    }

    #[test]
    fn a_terminal_variable_with_spaces_is_not_a_program_name() {
        let has = only(&["xterm"]);
        assert_eq!(
            terminal_prefix(Some("my term -x"), &has),
            words(&["xterm", "-e"])
        );
        assert_eq!(terminal_prefix(Some("  "), &has), words(&["xterm", "-e"]));
    }

    #[test]
    fn each_known_terminal_gets_its_execute_argument() {
        let cases: &[(&str, &[&str])] = &[
            ("alacritty", &["alacritty", "-e"]),
            ("ghostty", &["ghostty", "-e"]),
            ("kitty", &["kitty"]),
            ("konsole", &["konsole", "-e"]),
            ("gnome-terminal", &["gnome-terminal", "--"]),
            ("xterm", &["xterm", "-e"]),
        ];
        for (name, expected) in cases {
            let only_this = move |n: &str| n == *name;
            assert_eq!(terminal_prefix(None, only_this), words(expected), "{name}");
        }
    }

    #[test]
    fn no_terminal_means_none() {
        assert_eq!(terminal_prefix(None, |_| false), None);
    }

    #[test]
    fn a_named_terminal_gets_its_own_argument_not_the_default() {
        let has = |name: &str| name != "xdg-terminal-exec";
        assert_eq!(
            terminal_prefix(Some("gnome-terminal"), has),
            words(&["gnome-terminal", "--"])
        );
        assert_eq!(terminal_prefix(Some("kitty"), has), words(&["kitty"]));
        assert_eq!(terminal_prefix(Some("foot"), has), words(&["foot", "-e"]));
        assert_eq!(
            terminal_prefix(Some("mything"), has),
            words(&["mything", "-e"])
        );
    }

    #[test]
    fn an_absolute_terminal_path_is_matched_by_its_file_name() {
        let has = |name: &str| name == "/usr/bin/gnome-terminal";
        assert_eq!(
            terminal_prefix(Some("/usr/bin/gnome-terminal"), has),
            words(&["/usr/bin/gnome-terminal", "--"])
        );
        // Not an executable file, so the known list is tried instead.
        assert_eq!(
            terminal_prefix(Some("/no/such/kitty"), |n| n == "xterm"),
            words(&["xterm", "-e"])
        );
    }

    #[test]
    fn the_command_follows_the_terminal_words_unchanged() {
        let prefix = words(&["gnome-terminal", "--"]).unwrap();
        let argv = vec![OsString::from("-a b"), OsString::from("'q'")];
        assert_eq!(
            in_terminal(&prefix, &argv),
            vec![
                OsString::from("gnome-terminal"),
                OsString::from("--"),
                OsString::from("-a b"),
                OsString::from("'q'"),
            ]
        );
    }
}
