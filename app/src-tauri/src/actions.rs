//! Actions on a result: open a file, show it in its folder, copy its path, start an app.
//!
//! A file action first asks the engine about the file, and acts only on the path the engine
//! answers with, and only if the file is on disk. The page sends an id and a path it got
//! from a search; the engine decides whether that pair is real.
//!
//! The decisions are plain functions over `Deps`, so tests use fakes for the engine, the
//! opener, the spawner and the clipboard. The Tauri commands at the bottom run them on a
//! worker thread, never on the UI thread. The clipboard is the one call that must run on the
//! GTK thread; see `gtk_side`.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use spotcast_platform::apps::{self, AppError, LaunchCommand};
use spotcast_platform::launch;
use spotcast_platform::open::{self, OpenError};
use spotcast_platform::open_at::Location;
use spotcast_platform::paths;
use spotcast_proto::{Body, FileRef, ReplyBody, error_code};
use tauri::AppHandle;

use crate::bridge;
use crate::engine::{REQUEST_TIME, request};
use crate::gtk_side;
use crate::window;

const NOT_IN_INDEX: &str = "This file is not in the index any more. Search again.";
const GONE: &str = "This file is no longer on disk.";
const UNEXPECTED: &str = "The search engine gave an answer the launcher does not understand.";
const BAD_APP: &str = "That application cannot be started. Search for it again.";
const NO_TERMINAL: &str =
    "No terminal program was found. Install xdg-terminal-exec or set the TERMINAL variable.";

/// Asks the engine. `Err` is a sentence for the user, for example when the engine is not
/// running.
pub trait Engine {
    fn ask(&self, body: Body) -> Result<ReplyBody, String>;
}

pub trait Opener {
    /// Opens the file, at the page or line when the program can show it there.
    fn open(&self, path: &Path, location: Location) -> Result<(), OpenError>;
    fn reveal(&self, path: &Path) -> Result<(), OpenError>;
}

pub trait Spawner {
    /// Starts the program, with its folder, and returns without waiting for it.
    fn spawn(&self, argv: &[OsString], dir: Option<&Path>) -> Result<(), String>;
    /// The words that run a program in a terminal, if the system has one.
    fn terminal(&self) -> Option<Vec<String>>;
}

pub trait Clipboard {
    fn set_text(&self, text: &str) -> Result<(), String>;
}

/// Everything an action needs. Tests fill it with fakes.
pub struct Deps<'a> {
    pub engine: &'a dyn Engine,
    pub opener: &'a dyn Opener,
    pub spawner: &'a dyn Spawner,
    pub clipboard: &'a dyn Clipboard,
    /// The command for an application id, as `apps::command` gives it.
    pub lookup: &'a dyn Fn(&str) -> Result<LaunchCommand, AppError>,
    pub home: Option<PathBuf>,
}

/// The file the engine confirms for `file_id` at `path`, if it is on disk. The path of the
/// answer is the one to use, not the one the page sent.
fn existing(deps: &Deps, file_id: i64, path: &str) -> Result<FileRef, String> {
    let file = match deps.engine.ask(Body::Resolve {
        file_id,
        path: path.to_string(),
    })? {
        ReplyBody::File { file } => file,
        ReplyBody::Error { code, .. } if code == error_code::NOT_FOUND => {
            return Err(NOT_IN_INDEX.to_string());
        }
        ReplyBody::Error { message, .. } => return Err(message),
        _ => return Err(UNEXPECTED.to_string()),
    };
    if file.exists {
        Ok(file)
    } else {
        Err(GONE.to_string())
    }
}

/// Opens an indexed file. `accepted` is called once the engine has confirmed the file and
/// before opening starts, so the launcher can go away first. Opening can take a second or
/// so; a failure comes back as the error.
pub fn file_open(
    deps: &Deps,
    file_id: i64,
    path: &str,
    location: Location,
    accepted: &dyn Fn(),
) -> Result<(), String> {
    let file = existing(deps, file_id, path)?;
    accepted();
    deps.opener
        .open(Path::new(&file.path), location)
        .map_err(|e| e.to_string())?;
    // Ranks the file higher next time. Not recording it does not matter to the user.
    let _ = deps.engine.ask(Body::Used {
        kind: "file".to_string(),
        key: file.path,
    });
    Ok(())
}

/// Shows an indexed file in its folder. Same rules as `file_open`, without the record.
pub fn file_reveal(
    deps: &Deps,
    file_id: i64,
    path: &str,
    accepted: &dyn Fn(),
) -> Result<(), String> {
    let file = existing(deps, file_id, path)?;
    accepted();
    deps.opener
        .reveal(Path::new(&file.path))
        .map_err(|e| e.to_string())
}

/// Puts the path of an indexed file on the clipboard, exactly as the engine has it.
pub fn file_copy(deps: &Deps, file_id: i64, path: &str) -> Result<(), String> {
    let file = existing(deps, file_id, path)?;
    deps.clipboard.set_text(&file.path)
}

/// Starts an application by its id. The id is checked first, so no path can come in. The
/// application runs in a terminal when its entry asks for one.
pub fn app_launch(deps: &Deps, id: &str, accepted: &dyn Fn()) -> Result<(), String> {
    if !apps::plain_id(id) {
        return Err(BAD_APP.to_string());
    }
    let command = (deps.lookup)(id).map_err(|e| e.to_string())?;
    let argv = if command.terminal {
        let prefix = deps
            .spawner
            .terminal()
            .ok_or_else(|| NO_TERMINAL.to_string())?;
        launch::in_terminal(&prefix, &command.argv)
    } else {
        command.argv
    };
    let dir = command.working_dir.or_else(|| deps.home.clone());
    deps.spawner.spawn(&argv, dir.as_deref())?;
    accepted();
    let _ = deps.engine.ask(Body::Used {
        kind: "app".to_string(),
        key: id.to_string(),
    });
    Ok(())
}

/// The environment as this program was started with it. Taken first thing in `main`, before
/// Tauri or WebKit set anything.
static STARTUP_ENV: OnceLock<BTreeMap<OsString, OsString>> = OnceLock::new();

pub fn remember_startup_env() {
    STARTUP_ENV.get_or_init(|| std::env::vars_os().collect());
}

/// The variables this program has set or changed since it started, as changes for a child:
/// the value it had at start, or `None` if it had none. Variables the user set are left alone.
pub fn child_env_changes() -> Vec<(OsString, Option<OsString>)> {
    let Some(startup) = STARTUP_ENV.get() else {
        return Vec::new();
    };
    let now: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    env_changes(startup, &now)
}

/// The changes that turn `now` back into `startup`, for the names that differ.
pub fn env_changes(
    startup: &BTreeMap<OsString, OsString>,
    now: &BTreeMap<OsString, OsString>,
) -> Vec<(OsString, Option<OsString>)> {
    let mut changes = Vec::new();
    for (name, value) in now {
        if startup.get(name) != Some(value) {
            changes.push((name.clone(), startup.get(name).cloned()));
        }
    }
    for (name, value) in startup {
        if !now.contains_key(name) {
            changes.push((name.clone(), Some(value.clone())));
        }
    }
    changes
}

/// The engine, through a connection of its own.
struct Link;

impl Engine for Link {
    fn ask(&self, body: Body) -> Result<ReplyBody, String> {
        request(&bridge::engine_socket(), body, REQUEST_TIME)
    }
}

struct System;

impl Opener for System {
    fn open(&self, path: &Path, location: Location) -> Result<(), OpenError> {
        open::open_at_with_env(path, location, &child_env_changes())
    }

    fn reveal(&self, path: &Path) -> Result<(), OpenError> {
        open::reveal_with_env(path, &child_env_changes())
    }
}

impl Spawner for System {
    fn spawn(&self, argv: &[OsString], dir: Option<&Path>) -> Result<(), String> {
        launch::spawn_detached_with_env(argv, dir, &child_env_changes())
            .map_err(|e| format!("The application could not be started: {e}"))
    }

    fn terminal(&self) -> Option<Vec<String>> {
        let variable = std::env::var("TERMINAL").ok();
        launch::terminal_prefix(variable.as_deref(), launch::on_path)
    }
}

struct Clip(AppHandle);

impl Clipboard for Clip {
    fn set_text(&self, text: &str) -> Result<(), String> {
        gtk_side::copy_text(&self.0, text)
    }
}

/// Runs one action on a worker thread. With `hide`, the launcher goes away as soon as the
/// action is accepted. If the action then fails, the launcher comes back, and the error is
/// the reply, so the page shows it there.
async fn run<F>(app: AppHandle, hide: bool, action: F) -> Result<(), String>
where
    F: FnOnce(&Deps, &dyn Fn()) -> Result<(), String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || {
        let lookup = |id: &str| apps::command(id);
        let engine = Link;
        let opener = System;
        let clipboard = Clip(app.clone());
        let deps = Deps {
            engine: &engine,
            opener: &opener,
            spawner: &opener,
            clipboard: &clipboard,
            lookup: &lookup,
            home: paths::home_dir(),
        };
        let hidden = Cell::new(false);
        let accepted = || {
            if hide {
                window::hide_for_action(&app);
                hidden.set(true);
            }
        };
        let result = action(&deps, &accepted);
        if result.is_err() && hidden.get() {
            window::show_again(&app);
        }
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The page and line the page sent, checked: a number of 0, or one that is not a real place, is
/// dropped. The file still opens, at its start.
pub fn location_for(page: Option<u32>, line: Option<u32>) -> Location {
    Location { page, line }.checked()
}

#[tauri::command]
pub async fn open_file(
    app: AppHandle,
    file_id: i64,
    path: String,
    page: Option<u32>,
    line: Option<u32>,
) -> Result<(), String> {
    let location = location_for(page, line);
    run(app, true, move |deps, accepted| {
        file_open(deps, file_id, &path, location, accepted)
    })
    .await
}

#[tauri::command]
pub async fn reveal_file(app: AppHandle, file_id: i64, path: String) -> Result<(), String> {
    run(app, true, move |deps, accepted| {
        file_reveal(deps, file_id, &path, accepted)
    })
    .await
}

#[tauri::command]
pub async fn copy_path(app: AppHandle, file_id: i64, path: String) -> Result<(), String> {
    run(app, false, move |deps, _| file_copy(deps, file_id, &path)).await
}

#[tauri::command]
pub async fn launch_app(app: AppHandle, id: String) -> Result<(), String> {
    run(app, true, move |deps, accepted| {
        app_launch(deps, &id, accepted)
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use spotcast_platform::open_at::MAX_POSITION;

    use super::*;

    const ENGINE_DOWN: &str = "The search engine is not running. Start it with `spotcastd`.";

    /// Records what it is asked and answers `Resolve` with `resolve`, and `Used` with done.
    struct FakeEngine {
        resolve: Result<ReplyBody, String>,
        asked: RefCell<Vec<Body>>,
    }

    impl FakeEngine {
        fn answering(resolve: Result<ReplyBody, String>) -> Self {
            Self {
                resolve,
                asked: RefCell::new(Vec::new()),
            }
        }

        fn file(path: &str, exists: bool) -> Self {
            Self::answering(Ok(ReplyBody::File {
                file: FileRef {
                    id: 7,
                    path: path.to_string(),
                    kind: "file".to_string(),
                    exists,
                },
            }))
        }

        fn used(&self) -> Vec<(String, String)> {
            self.asked
                .borrow()
                .iter()
                .filter_map(|b| match b {
                    Body::Used { kind, key } => Some((kind.clone(), key.clone())),
                    _ => None,
                })
                .collect()
        }
    }

    impl Engine for FakeEngine {
        fn ask(&self, body: Body) -> Result<ReplyBody, String> {
            let answer = match &body {
                Body::Resolve { .. } => self.resolve.clone(),
                Body::Used { .. } => Ok(ReplyBody::Done { count: None }),
                _ => Err("unexpected request".to_string()),
            };
            self.asked.borrow_mut().push(body);
            answer
        }
    }

    #[derive(Default)]
    struct FakeOpener {
        fail: bool,
        calls: RefCell<Vec<(&'static str, PathBuf)>>,
        locations: RefCell<Vec<Location>>,
    }

    impl Opener for FakeOpener {
        fn open(&self, path: &Path, location: Location) -> Result<(), OpenError> {
            self.calls.borrow_mut().push(("open", path.to_path_buf()));
            self.locations.borrow_mut().push(location);
            if self.fail {
                Err(OpenError::Failed)
            } else {
                Ok(())
            }
        }

        fn reveal(&self, path: &Path) -> Result<(), OpenError> {
            self.calls.borrow_mut().push(("reveal", path.to_path_buf()));
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeSpawner {
        terminal: Option<Vec<String>>,
        calls: RefCell<Vec<(Vec<OsString>, Option<PathBuf>)>>,
    }

    impl Spawner for FakeSpawner {
        fn spawn(&self, argv: &[OsString], dir: Option<&Path>) -> Result<(), String> {
            self.calls
                .borrow_mut()
                .push((argv.to_vec(), dir.map(Path::to_path_buf)));
            Ok(())
        }

        fn terminal(&self) -> Option<Vec<String>> {
            self.terminal.clone()
        }
    }

    #[derive(Default)]
    struct FakeClipboard {
        text: RefCell<Vec<String>>,
    }

    impl Clipboard for FakeClipboard {
        fn set_text(&self, text: &str) -> Result<(), String> {
            self.text.borrow_mut().push(text.to_string());
            Ok(())
        }
    }

    fn app_command(terminal: bool, dir: Option<&str>) -> LaunchCommand {
        LaunchCommand {
            argv: vec![OsString::from("tool"), OsString::from("-x")],
            working_dir: dir.map(PathBuf::from),
            terminal,
        }
    }

    /// Runs `check` with fakes built around `engine`, and the given launch lookup.
    fn with_deps<R>(
        engine: &FakeEngine,
        opener: &FakeOpener,
        spawner: &FakeSpawner,
        clipboard: &FakeClipboard,
        check: impl FnOnce(&Deps) -> R,
    ) -> R {
        let lookup = |id: &str| -> Result<LaunchCommand, AppError> {
            if id == "tool.desktop" {
                Ok(app_command(false, Some("/work")))
            } else {
                Err(AppError::NotFound)
            }
        };
        let deps = Deps {
            engine,
            opener,
            spawner,
            clipboard,
            lookup: &lookup,
            home: Some(PathBuf::from("/home/u")),
        };
        check(&deps)
    }

    fn no_op() {}

    #[test]
    fn a_file_the_engine_does_not_know_is_not_opened() {
        let engine = FakeEngine::answering(Ok(ReplyBody::Error {
            code: error_code::NOT_FOUND.to_string(),
            message: "no".to_string(),
        }));
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let accepted = Cell::new(false);
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_open(deps, 7, "/x/a", Location::default(), &|| accepted.set(true))
        });
        assert_eq!(result, Err(NOT_IN_INDEX.to_string()));
        assert!(opener.calls.borrow().is_empty());
        assert!(engine.used().is_empty());
        assert!(!accepted.get());
    }

    #[test]
    fn a_down_engine_runs_nothing() {
        let engine = FakeEngine::answering(Err(ENGINE_DOWN.to_string()));
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_reveal(deps, 7, "/x/a", &no_op)
        });
        assert_eq!(result, Err(ENGINE_DOWN.to_string()));
        assert!(opener.calls.borrow().is_empty());
        let copy = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_copy(deps, 7, "/x/a")
        });
        assert_eq!(copy, Err(ENGINE_DOWN.to_string()));
        assert!(clip.text.borrow().is_empty());
    }

    #[test]
    fn a_file_that_is_gone_is_not_opened() {
        let engine = FakeEngine::file("/x/a", false);
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_open(deps, 7, "/x/a", Location::default(), &no_op)
        });
        assert_eq!(result, Err(GONE.to_string()));
        assert!(opener.calls.borrow().is_empty());
        assert!(engine.used().is_empty());
    }

    #[test]
    fn the_path_acted_on_is_the_engines_not_the_pages() {
        let engine = FakeEngine::file("/home/u/Docs/real.txt", true);
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_open(deps, 7, "/somewhere/else.txt", Location::default(), &no_op)
        });
        assert_eq!(result, Ok(()));
        assert_eq!(
            opener.calls.borrow().as_slice(),
            &[("open", PathBuf::from("/home/u/Docs/real.txt"))]
        );
        assert_eq!(
            engine.used(),
            vec![("file".to_string(), "/home/u/Docs/real.txt".to_string())]
        );
    }

    #[test]
    fn a_position_is_handed_to_the_opener() {
        let engine = FakeEngine::file("/x/a.pdf", true);
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let page = Location {
            page: Some(3),
            line: None,
        };
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_open(deps, 7, "/x/a.pdf", page, &no_op)
        });
        assert_eq!(result, Ok(()));
        assert_eq!(opener.locations.borrow().as_slice(), &[page]);
        assert_eq!(
            engine.used(),
            vec![("file".to_string(), "/x/a.pdf".to_string())]
        );
    }

    #[test]
    fn a_position_outside_the_valid_range_is_dropped_before_opening() {
        assert_eq!(location_for(Some(0), Some(0)), Location::default());
        assert_eq!(
            location_for(Some(MAX_POSITION + 1), None),
            Location::default()
        );
        assert_eq!(
            location_for(Some(12), None),
            Location {
                page: Some(12),
                line: None
            }
        );
        assert_eq!(
            location_for(None, Some(MAX_POSITION)),
            Location {
                page: None,
                line: Some(MAX_POSITION)
            }
        );
    }

    #[test]
    fn open_hides_once_accepted_and_reveal_does_not_record_a_use() {
        let engine = FakeEngine::file("/x/a", true);
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let accepted = Cell::new(0);
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_reveal(deps, 7, "/x/a", &|| accepted.set(accepted.get() + 1))
        });
        assert_eq!(result, Ok(()));
        assert_eq!(accepted.get(), 1);
        assert_eq!(opener.calls.borrow()[0].0, "reveal");
        assert!(engine.used().is_empty());
    }

    #[test]
    fn a_failed_open_is_an_error_after_the_launcher_was_told() {
        let engine = FakeEngine::file("/x/a", true);
        let opener = FakeOpener {
            fail: true,
            ..Default::default()
        };
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let accepted = Cell::new(0);
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_open(deps, 7, "/x/a", Location::default(), &|| {
                accepted.set(accepted.get() + 1)
            })
        });
        assert_eq!(result, Err(OpenError::Failed.to_string()));
        assert_eq!(accepted.get(), 1);
        assert!(engine.used().is_empty());
    }

    #[test]
    fn copy_puts_the_engines_path_on_the_clipboard_and_records_nothing() {
        let engine = FakeEngine::file("/x/My  'a' -b.txt", true);
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            file_copy(deps, 7, "/x/other")
        });
        assert_eq!(result, Ok(()));
        assert_eq!(clip.text.borrow().as_slice(), ["/x/My  'a' -b.txt"]);
        assert!(engine.used().is_empty());
        assert!(opener.calls.borrow().is_empty());
    }

    #[test]
    fn odd_names_reach_the_opener_unchanged() {
        let names = [
            "/x/-rf 'quoted' \"double\" with  spaces.txt",
            "/x/--help",
            "/x/tab\tname",
            "/x/back\\slash $HOME `cmd`.md",
        ];
        for name in names {
            let engine = FakeEngine::file(name, true);
            let opener = FakeOpener::default();
            let spawner = FakeSpawner::default();
            let clip = FakeClipboard::default();
            let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
                file_open(deps, 7, name, Location::default(), &no_op)
            });
            assert_eq!(result, Ok(()));
            assert_eq!(opener.calls.borrow()[0].1, PathBuf::from(name));
        }
    }

    #[test]
    fn an_app_is_launched_in_its_folder_and_recorded() {
        let engine = FakeEngine::answering(Ok(ReplyBody::Done { count: None }));
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let accepted = Cell::new(false);
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            app_launch(deps, "tool.desktop", &|| accepted.set(true))
        });
        assert_eq!(result, Ok(()));
        assert!(accepted.get());
        let calls = spawner.calls.borrow();
        assert_eq!(
            calls[0].0,
            vec![OsString::from("tool"), OsString::from("-x")]
        );
        assert_eq!(calls[0].1, Some(PathBuf::from("/work")));
        assert_eq!(
            engine.used(),
            vec![("app".to_string(), "tool.desktop".to_string())]
        );
    }

    #[test]
    fn an_app_without_a_folder_starts_in_the_home_folder() {
        let engine = FakeEngine::answering(Ok(ReplyBody::Done { count: None }));
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let lookup = |_: &str| -> Result<LaunchCommand, AppError> { Ok(app_command(false, None)) };
        let deps = Deps {
            engine: &engine,
            opener: &opener,
            spawner: &spawner,
            clipboard: &clip,
            lookup: &lookup,
            home: Some(PathBuf::from("/home/u")),
        };
        app_launch(&deps, "tool.desktop", &no_op).unwrap();
        assert_eq!(spawner.calls.borrow()[0].1, Some(PathBuf::from("/home/u")));
    }

    #[test]
    fn a_terminal_app_runs_its_command_after_the_terminal_words() {
        let engine = FakeEngine::answering(Ok(ReplyBody::Done { count: None }));
        let opener = FakeOpener::default();
        let spawner = FakeSpawner {
            terminal: Some(vec!["foot".to_string(), "-e".to_string()]),
            ..Default::default()
        };
        let clip = FakeClipboard::default();
        let lookup = |_: &str| -> Result<LaunchCommand, AppError> { Ok(app_command(true, None)) };
        let deps = Deps {
            engine: &engine,
            opener: &opener,
            spawner: &spawner,
            clipboard: &clip,
            lookup: &lookup,
            home: None,
        };
        app_launch(&deps, "tool.desktop", &no_op).unwrap();
        assert_eq!(
            spawner.calls.borrow()[0].0,
            vec![
                OsString::from("foot"),
                OsString::from("-e"),
                OsString::from("tool"),
                OsString::from("-x"),
            ]
        );
    }

    #[test]
    fn a_terminal_app_without_a_terminal_is_not_started() {
        let engine = FakeEngine::answering(Ok(ReplyBody::Done { count: None }));
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let lookup = |_: &str| -> Result<LaunchCommand, AppError> { Ok(app_command(true, None)) };
        let deps = Deps {
            engine: &engine,
            opener: &opener,
            spawner: &spawner,
            clipboard: &clip,
            lookup: &lookup,
            home: None,
        };
        assert_eq!(
            app_launch(&deps, "tool.desktop", &no_op),
            Err(NO_TERMINAL.to_string())
        );
        assert!(spawner.calls.borrow().is_empty());
        assert!(engine.used().is_empty());
    }

    #[test]
    fn ids_with_folders_are_refused_before_anything_is_looked_up() {
        let engine = FakeEngine::answering(Ok(ReplyBody::Done { count: None }));
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let looked = Cell::new(false);
        let lookup = |_: &str| -> Result<LaunchCommand, AppError> {
            looked.set(true);
            Ok(app_command(false, None))
        };
        let deps = Deps {
            engine: &engine,
            opener: &opener,
            spawner: &spawner,
            clipboard: &clip,
            lookup: &lookup,
            home: None,
        };
        for id in [
            "../x.desktop",
            "/usr/share/applications/x.desktop",
            "a\\b.desktop",
            ".hidden.desktop",
            "x.txt",
            ".desktop",
            "",
        ] {
            assert_eq!(
                app_launch(&deps, id, &no_op),
                Err(BAD_APP.to_string()),
                "{id}"
            );
        }
        assert!(!looked.get());
        assert!(spawner.calls.borrow().is_empty());
    }

    #[test]
    fn an_app_the_list_does_not_have_is_not_started() {
        let engine = FakeEngine::answering(Ok(ReplyBody::Done { count: None }));
        let opener = FakeOpener::default();
        let spawner = FakeSpawner::default();
        let clip = FakeClipboard::default();
        let result = with_deps(&engine, &opener, &spawner, &clip, |deps| {
            app_launch(deps, "gone.desktop", &no_op)
        });
        assert_eq!(result, Err(AppError::NotFound.to_string()));
        assert!(spawner.calls.borrow().is_empty());
    }

    #[test]
    fn env_changes_restore_what_the_program_set_and_keep_the_rest() {
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<OsString, OsString> {
            pairs
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .collect()
        };
        let startup = map(&[
            ("HOME", "/home/u"),
            ("GDK_BACKEND", "wayland"),
            ("OLD", "1"),
        ]);
        let now = map(&[
            ("HOME", "/home/u"),
            ("GST_PLUGIN_PATH", "/tmp/plugins"),
            ("GDK_BACKEND", "x11"),
        ]);
        let mut changes = env_changes(&startup, &now);
        changes.sort();
        let expect =
            |name: &str, value: Option<&str>| (OsString::from(name), value.map(OsString::from));
        assert_eq!(
            changes,
            vec![
                expect("GDK_BACKEND", Some("wayland")),
                expect("GST_PLUGIN_PATH", None),
                expect("OLD", Some("1")),
            ]
        );
        assert!(env_changes(&startup, &startup).is_empty());
    }
}
