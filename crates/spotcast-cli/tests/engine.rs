//! The `spotcast` commands against an engine started in this process.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use spotcast_engine::{Config, Engine, ShutdownHandle};

/// A temp home folder, an engine in it, and a way to run `spotcast` against it.
struct Setup {
    /// First, so the engine stops before its folder goes.
    engine: Option<Engine>,
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("docs")).unwrap();
        let mut setup = Setup { engine: None, dir };
        setup.start_engine();
        setup
    }

    fn home(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn socket(&self) -> PathBuf {
        self.home().join("run").join("engine.sock")
    }

    fn start_engine(&mut self) {
        let engine = Engine::start(
            Config {
                data_dir: self.home().join("data"),
                socket_path: self.socket(),
                private_socket_dir: true,
                models_dir: Some(self.home().join("models")),
                home_dir: None,
            },
            ShutdownHandle::new(),
        )
        .unwrap();
        self.engine = Some(engine);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_spotcast"));
        command
            .args(args)
            .current_dir(self.home())
            .env("HOME", self.home())
            .env("SPOTCAST_SOCKET", self.socket())
            .env("SPOTCAST_DATA_DIR", self.home().join("data"))
            .env("SPOTCAST_MODELS_DIR", self.home().join("models"))
            .env_remove("XDG_RUNTIME_DIR");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn wait_indexed(&self, files: u64) {
        let start = Instant::now();
        loop {
            let json: serde_json::Value =
                serde_json::from_str(&self.ok(&["status", "--json"])).unwrap();
            let work = ["waiting", "retrying", "running"]
                .iter()
                .map(|k| json[k].as_u64().unwrap())
                .sum::<u64>();
            if json["files"] == files && work == 0 && json["scanning"] == false {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{json}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn the_commands_work_from_adding_a_folder_to_removing_it() {
    let setup = Setup::new();
    let docs = setup.home().join("docs");
    write(
        &docs.join("quarterly.txt"),
        "revenue grew a lot\nthe zebra crossed\n",
    );
    write(&docs.join("sub").join("notes.txt"), "plain notes\n");

    // A relative path is made absolute.
    let added = setup.ok(&["folders", "add", "docs"]);
    assert!(added.starts_with("Added ~/docs."), "{added}");
    setup.wait_indexed(2);
    // Listed as plain once its first scan is done.
    assert_eq!(setup.ok(&["folders", "list"]), "~/docs\n");

    // No text model is installed here, so the meaning search hint follows the summary.
    let status = setup.ok(&["status"]);
    assert_eq!(
        status,
        "Up to date: 2 files in 1 folder\n\
         Meaning search is waiting for its model: 2 files waiting. Run `spotcast documents setup`.\n\
         Index size: 0 MB, no limit\n"
    );

    let found = setup.ok(&["search", "quarterly"]);
    assert_eq!(found, "quarterly.txt\n  ~/docs\n");

    // Several words are one query; contents show the line and snippet.
    let found = setup.ok(&["search", "zebra", "crossed"]);
    assert_eq!(found, "quarterly.txt\n  ~/docs\n  2: the zebra crossed\n");

    let json: serde_json::Value =
        serde_json::from_str(&setup.ok(&["search", "zebra", "--json", "--limit", "5"])).unwrap();
    assert_eq!(json[0]["name"], "quarterly.txt");
    assert_eq!(json[0]["reason"], "contents");
    assert_eq!(json[0]["snippet_parts"][1]["hit"], true);

    assert_eq!(setup.ok(&["search", "nothingmatchesthis"]), "No matches.\n");
    // The switch is accepted. The test engine has no photo model, so nothing differs.
    let found = setup.ok(&["search", "quarterly", "--no-photos"]);
    assert_eq!(found, "quarterly.txt\n  ~/docs\n");

    setup.ok(&["rescan"]);
    assert!(setup.ok(&["pause"]).contains("paused"));
    assert!(setup.ok(&["resume"]).contains("resumed"));
    assert_eq!(setup.ok(&["failures"]), "No files failed.\n");
    assert_eq!(setup.ok(&["retry"]), "Queued 0 files again.\n");

    let removed = setup.ok(&["folders", "remove", "docs"]);
    assert_eq!(removed, "Removed ~/docs.\n");
    assert_eq!(setup.ok(&["search", "quarterly"]), "No matches.\n");
    assert!(
        setup
            .ok(&["folders", "list"])
            .starts_with("No folders yet.")
    );
}

#[test]
fn results_do_not_carry_escape_codes_into_the_terminal_or_a_pipe() {
    let setup = Setup::new();
    let docs = setup.home().join("docs");
    write(&docs.join("evil\u{1b}[31mname.txt"), "body\n");
    setup.ok(&["folders", "add", "docs"]);
    setup.wait_indexed(1);
    let out = setup.ok(&["search", "evil"]);
    assert!(!out.contains('\u{1b}'), "{out:?}");
    assert!(out.contains("\\u{1b}"), "{out:?}");
}

#[test]
fn without_an_engine_the_message_is_clear_and_the_code_is_2() {
    let setup = Setup::new();
    let mut setup = setup;
    setup.engine.take().unwrap().stop();
    for args in [
        &["status"][..],
        &["search", "x"],
        &["folders", "list"],
        &["pause"],
    ] {
        let out = setup.run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).trim(),
            "The engine is not running. Start it with `spotcastd`, or run `spotcast service install` to start it at login."
        );
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn engine_errors_are_shown_plainly_with_a_failing_code() {
    let setup = Setup::new();
    let out = setup.run(&["folders", "add", "does-not-exist"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.starts_with("error: not an existing folder"), "{text}");

    let out = setup.run(&["folders", "remove", "docs"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("has not been added"));

    // Bad use is caught before anything is sent.
    assert_eq!(setup.run(&["search"]).status.code(), Some(2));
    assert!(!setup.run(&["search", "x", "--limit", "0"]).status.success());
    assert!(
        !setup
            .run(&["search", "x", "--limit", "201"])
            .status
            .success()
    );
    assert!(!setup.run(&["search", "   "]).status.success());
}

#[test]
fn service_print_shows_the_unit_without_installing_anything() {
    let setup = Setup::new();
    let text = setup.ok(&["service", "print"]);
    assert!(text.contains("[Service]"), "{text}");
    assert!(text.contains("ExecStart=\""), "{text}");
    assert!(text.contains("WantedBy=default.target"));
    assert!(!setup.home().join(".config").exists());
}
