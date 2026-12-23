//! Starting the engine at login, as a systemd user service.
//!
//! The unit text is a pure function. Install, uninstall and status run `systemctl --user`
//! through a `CommandRunner`, so tests can use a fake one.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const UNIT_NAME: &str = "spotcast.service";

#[derive(Debug)]
pub enum ServiceError {
    /// The path of `spotcastd` cannot be written in a unit file.
    BadPath(&'static str),
    Io(io::Error),
    /// `systemctl` ran and said no. Holds what it printed.
    Systemctl(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServiceError::BadPath(why) => write!(f, "cannot use this path in a service: {why}"),
            ServiceError::Io(e) => write!(f, "{e}"),
            ServiceError::Systemctl(text) => write!(f, "systemctl failed: {text}"),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<io::Error> for ServiceError {
    fn from(e: io::Error) -> Self {
        ServiceError::Io(e)
    }
}

/// The text of the unit for the engine at `exe`.
pub fn unit_text(exe: &Path) -> Result<String, ServiceError> {
    unit_text_with_args(exe, &[])
}

/// The text of the unit that runs `program` with `args`, such as the AppImage file and
/// `engine`. Each word is quoted on its own.
pub fn unit_text_with_args(program: &Path, args: &[&str]) -> Result<String, ServiceError> {
    let exe = checked_path(program)?;
    let mut exec = quote_exec(exe);
    for arg in args {
        if arg.chars().any(char::is_control) {
            return Err(ServiceError::BadPath(
                "an argument contains a control character",
            ));
        }
        exec.push(' ');
        exec.push_str(&quote_exec(arg));
    }
    Ok(format!(
        "[Unit]\n\
         Description=Spotcast file search engine\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={}\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         RestartPreventExitStatus=3\n\
         TimeoutStopSec=20\n\
         NoNewPrivileges=yes\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        exec
    ))
}

/// The program path as text, if it can go in a unit file.
fn checked_path(program: &Path) -> Result<&str, ServiceError> {
    let exe = program
        .to_str()
        .ok_or(ServiceError::BadPath("it is not valid Unicode"))?;
    if exe.chars().any(char::is_control) {
        return Err(ServiceError::BadPath("it contains a control character"));
    }
    if !exe.starts_with('/') {
        return Err(ServiceError::BadPath("it is not absolute"));
    }
    Ok(exe)
}

/// Quotes a program path for `ExecStart=`. systemd reads `\` and `"` inside quotes, and
/// expands `%` specifiers everywhere, so `%` is written twice. It does not substitute
/// variables in the program path itself, so `$` stays as it is.
fn quote_exec(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    out.push('"');
    for c in path.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Where user units live: `~/.config/systemd/user`.
pub fn default_unit_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.config_dir().join("systemd").join("user"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `systemctl --user` with the given arguments.
pub trait CommandRunner {
    fn systemctl(&self, args: &[&str]) -> io::Result<CommandOutput>;
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn systemctl(&self, args: &[&str]) -> io::Result<CommandOutput> {
        if !cfg!(target_os = "linux") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the service is only supported with systemd on Linux for now, see issue #38",
            ));
        }
        let mut command = Command::new("systemctl");
        command.arg("--user").args(args);
        // systemctl is ours to start, so it gets the user's environment, not an AppImage's.
        crate::appimage::restore_env(&mut command);
        let output = command.output()?;
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

fn run_ok(runner: &dyn CommandRunner, args: &[&str]) -> Result<(), ServiceError> {
    let out = runner.systemctl(args)?;
    if out.success {
        Ok(())
    } else {
        Err(ServiceError::Systemctl(out.stderr.trim().to_string()))
    }
}

/// Writes the unit, then enables it and starts it now.
pub fn install(
    runner: &dyn CommandRunner,
    unit_dir: &Path,
    program: &Path,
    args: &[&str],
) -> Result<(), ServiceError> {
    let text = unit_text_with_args(program, args)?;
    fs::create_dir_all(unit_dir)?;
    fs::write(unit_dir.join(UNIT_NAME), text)?;
    run_ok(runner, &["daemon-reload"])?;
    run_ok(runner, &["enable", "--now", UNIT_NAME])
}

/// Stops and disables the service, then removes the unit. A service that was never
/// installed is not an error.
pub fn uninstall(runner: &dyn CommandRunner, unit_dir: &Path) -> Result<(), ServiceError> {
    let unit = unit_dir.join(UNIT_NAME);
    if unit.exists() {
        run_ok(runner, &["disable", "--now", UNIT_NAME])?;
        fs::remove_file(&unit)?;
        run_ok(runner, &["daemon-reload"])?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatus {
    pub installed: bool,
    /// What `systemctl is-enabled` said, such as "enabled" or "disabled".
    pub enabled: String,
    /// What `systemctl is-active` said, such as "active" or "inactive".
    pub active: String,
}

pub fn status(runner: &dyn CommandRunner, unit_dir: &Path) -> Result<ServiceStatus, ServiceError> {
    let installed = unit_dir.join(UNIT_NAME).exists();
    // These commands exit with an error code for "disabled" and "inactive", so only
    // the words they print count.
    let word = |command: &str| -> Result<String, ServiceError> {
        let out = runner.systemctl(&[command, UNIT_NAME])?;
        Ok(out.stdout.trim().to_string())
    };
    Ok(ServiceStatus {
        installed,
        enabled: word("is-enabled")?,
        active: word("is-active")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<Vec<String>>>,
        fail_on: Option<&'static str>,
    }

    impl CommandRunner for Fake {
        fn systemctl(&self, args: &[&str]) -> io::Result<CommandOutput> {
            self.calls
                .borrow_mut()
                .push(args.iter().map(|s| s.to_string()).collect());
            let failed = self.fail_on == args.first().copied();
            Ok(CommandOutput {
                success: !failed,
                stdout: if args[0] == "is-active" {
                    "active\n".into()
                } else {
                    "enabled\n".into()
                },
                stderr: if failed {
                    "no bus\n".into()
                } else {
                    String::new()
                },
            })
        }
    }

    fn calls(fake: &Fake) -> Vec<String> {
        fake.calls.borrow().iter().map(|c| c.join(" ")).collect()
    }

    #[test]
    fn the_unit_text_is_exactly_this() {
        let text = unit_text(Path::new("/opt/spotcast/spotcastd")).unwrap();
        assert_eq!(
            text,
            "[Unit]\n\
             Description=Spotcast file search engine\n\
             \n\
             [Service]\n\
             Type=simple\n\
             ExecStart=\"/opt/spotcast/spotcastd\"\n\
             Restart=on-failure\n\
             RestartSec=5\n\
             RestartPreventExitStatus=3\n\
             TimeoutStopSec=20\n\
             NoNewPrivileges=yes\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n"
        );
    }

    #[test]
    fn awkward_characters_in_the_path_are_quoted() {
        let cases = [
            ("/my apps/spotcastd", r#""/my apps/spotcastd""#),
            ("/100%/spotcastd", r#""/100%%/spotcastd""#),
            ("/a$HOME/spotcastd", r#""/a$HOME/spotcastd""#),
            ("/a$b c%d/spotcastd", r#""/a$b c%%d/spotcastd""#),
            (r#"/say "hi"/spotcastd"#, r#""/say \"hi\"/spotcastd""#),
            (r"/back\slash/spotcastd", r#""/back\\slash/spotcastd""#),
            ("/caf\u{e9}/spotcastd", "\"/caf\u{e9}/spotcastd\""),
        ];
        for (path, quoted) in cases {
            let text = unit_text(Path::new(path)).unwrap();
            assert!(
                text.contains(&format!("ExecStart={quoted}\n")),
                "{path} -> {text}"
            );
        }
    }

    #[test]
    fn an_appimage_unit_runs_the_appimage_file_with_engine() {
        let text = unit_text_with_args(
            Path::new("/home/u/Apps/Spotcast-0.1.0-x86_64.AppImage"),
            &["engine"],
        )
        .unwrap();
        assert!(
            text.contains("ExecStart=\"/home/u/Apps/Spotcast-0.1.0-x86_64.AppImage\" \"engine\"\n"),
            "{text}"
        );
        // Without arguments the line is the program alone, as before.
        assert!(
            unit_text(Path::new("/opt/spotcastd"))
                .unwrap()
                .contains("ExecStart=\"/opt/spotcastd\"\n")
        );
    }

    #[test]
    fn a_service_never_names_the_mount_folder_of_an_appimage() {
        let text =
            unit_text_with_args(Path::new("/home/u/Apps/Spotcast.AppImage"), &["engine"]).unwrap();
        assert!(!text.contains("/tmp/.mount"), "{text}");
    }

    #[test]
    fn paths_that_cannot_be_written_are_refused() {
        assert!(unit_text(Path::new("relative/spotcastd")).is_err());
        assert!(unit_text(Path::new("/a\nExecStart=/bin/evil")).is_err());
        assert!(unit_text(Path::new("/a\0b")).is_err());
    }

    #[test]
    fn install_writes_the_unit_then_reloads_and_enables() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("systemd").join("user");
        let fake = Fake::default();
        install(&fake, &dir, Path::new("/opt/spotcastd"), &[]).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(UNIT_NAME)).unwrap(),
            unit_text(Path::new("/opt/spotcastd")).unwrap()
        );
        assert_eq!(
            calls(&fake),
            ["daemon-reload", "enable --now spotcast.service"]
        );
    }

    #[test]
    fn install_reports_what_systemctl_said() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = Fake {
            fail_on: Some("enable"),
            ..Fake::default()
        };
        let err = install(&fake, tmp.path(), Path::new("/opt/spotcastd"), &[]).unwrap_err();
        assert!(err.to_string().contains("no bus"), "{err}");
    }

    #[test]
    fn uninstall_removes_the_unit_and_is_quiet_when_there_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        uninstall(&fake, tmp.path()).unwrap();
        assert!(calls(&fake).is_empty());

        install(&fake, tmp.path(), Path::new("/opt/spotcastd"), &[]).unwrap();
        let fake = Fake::default();
        uninstall(&fake, tmp.path()).unwrap();
        assert!(!tmp.path().join(UNIT_NAME).exists());
        assert_eq!(
            calls(&fake),
            ["disable --now spotcast.service", "daemon-reload"]
        );
    }

    #[test]
    fn status_reads_the_words_systemctl_prints() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let status = status(&fake, tmp.path()).unwrap();
        assert_eq!(
            status,
            ServiceStatus {
                installed: false,
                enabled: "enabled".into(),
                active: "active".into()
            }
        );
    }
}
