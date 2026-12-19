//! The Tauri side: the window, its events and the commands the page calls. All the
//! decisions come from `machine`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use spotcast_platform::ipc::Listener;
use spotcast_proto::launcher::{LauncherReply, LauncherRequest};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};

use crate::actions;
use crate::bridge;
use crate::control::{self, CONNECTION_TIME};
use crate::engine::Engine;
use crate::icons;
use crate::machine::{Action, Input, Machine};
use crate::media::{self, Media};
use crate::start::{Options, timing_enabled};
use crate::suggest;

const WINDOW: &str = "launcher";
/// The size of the window, in logical pixels. The same as in `tauri.conf.json`.
const WIDTH: f64 = 760.0;
const HEIGHT: f64 = 520.0;
/// Sent to the page after the window is shown, so it can focus and select its input.
const SHOWN_EVENT: &str = "launcher-shown";

pub(crate) struct Shared {
    machine: Mutex<Machine>,
    started: Instant,
    /// Print timings to stderr (SPOTCAST_LAUNCHER_TIMING=1).
    timing: bool,
    /// When the show that the page has not yet painted began.
    show_began: Mutex<Option<Instant>>,
}

impl Shared {
    fn input(&self, app: &AppHandle, input: Input, began: Instant) -> bool {
        let (action, visible) = {
            let mut machine = self.machine.lock().unwrap_or_else(PoisonError::into_inner);
            let action = machine.step(input, self.started.elapsed());
            (action, machine.visible())
        };
        match action {
            Action::None => {}
            Action::Show => self.show(app, began),
            Action::Hide => self.hide(app),
        }
        visible
    }

    fn show(&self, app: &AppHandle, began: Instant) {
        let Some(window) = app.get_webview_window(WINDOW) else {
            return;
        };
        // Wayland does not let a program place its own window, so there the window rules
        // of the compositor centre it. This works on X11 and Windows.
        // The size from the configuration, in case the window system changed it while hidden.
        let _ = window.set_size(tauri::LogicalSize::new(WIDTH, HEIGHT));
        let _ = window.center();
        let _ = window.show();
        let _ = window.set_focus();
        if self.timing {
            eprintln!("show mapped_ms={:.1}", ms(began.elapsed()));
            *self
                .show_began
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(began);
        }
        // Connect now if the engine was away, and have it load its text model.
        if let Some(engine) = app.try_state::<Engine>() {
            engine.on_show();
        }
        // Pictures may have changed while the launcher was hidden.
        if let Some(media) = app.try_state::<Media>() {
            media.clear_cache();
        }
        let _ = app.emit_to(WINDOW, SHOWN_EVENT, ());
    }

    fn hide(&self, app: &AppHandle) {
        if let Some(window) = app.get_webview_window(WINDOW) {
            let _ = window.hide();
        }
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[tauri::command]
fn page_ready(app: AppHandle, shared: tauri::State<'_, Arc<Shared>>) {
    shared.input(&app, Input::PageReady, Instant::now());
}

#[tauri::command]
fn hide_launcher(app: AppHandle, shared: tauri::State<'_, Arc<Shared>>) {
    shared.input(&app, Input::Hide, Instant::now());
}

/// Hides the launcher while an action runs, because the action has been accepted. It comes
/// back with `show_again` if the action fails.
pub fn hide_for_action(app: &AppHandle) {
    if let Some(shared) = app.try_state::<Arc<Shared>>() {
        shared.input(app, Input::Hide, Instant::now());
    }
}

/// Shows the launcher again after an action that hid it has failed.
pub fn show_again(app: &AppHandle) {
    if let Some(shared) = app.try_state::<Arc<Shared>>() {
        shared.input(app, Input::Show, Instant::now());
    }
}

/// The page has painted a frame after the window was shown.
#[tauri::command]
fn painted(shared: tauri::State<'_, Arc<Shared>>) {
    if !shared.timing {
        return;
    }
    let began = shared
        .show_began
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(began) = began {
        eprintln!("show painted_ms={:.1}", ms(began.elapsed()));
    }
}

pub fn run(options: Options, listener: Listener) -> Result<()> {
    let shared = Arc::new(Shared {
        machine: Mutex::new(Machine::new()),
        started: Instant::now(),
        timing: timing_enabled(),
        show_began: Mutex::new(None),
    });
    let for_events = shared.clone();
    let for_setup = shared.clone();
    let listener = Arc::new(listener);
    let media = Media::start(bridge::engine_socket());
    let for_protocol = media.clone();

    let app = tauri::Builder::default()
        .manage(shared)
        .manage(media)
        .register_asynchronous_uri_scheme_protocol("thumb", move |_context, request, responder| {
            for_protocol.protocol(request, responder);
        })
        .invoke_handler(tauri::generate_handler![
            page_ready,
            hide_launcher,
            painted,
            bridge::search,
            bridge::engine_state,
            bridge::launcher_info,
            bridge::engine_request,
            bridge::results_painted,
            actions::open_file,
            actions::reveal_file,
            actions::copy_path,
            actions::launch_app,
            media::preview,
            suggest::common_folders
        ])
        .register_asynchronous_uri_scheme_protocol("appicon", icons::serve)
        .on_window_event(move |window, event| {
            if window.label() != WINDOW {
                return;
            }
            let app = window.app_handle();
            match event {
                WindowEvent::Focused(true) => {
                    for_events.input(app, Input::FocusGained, Instant::now());
                }
                WindowEvent::Focused(false) => {
                    for_events.input(app, Input::FocusLost, Instant::now());
                }
                // Closing the window hides it. The program goes on.
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    for_events.input(app, Input::Hide, Instant::now());
                }
                _ => {}
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            // The link to the engine starts with the launcher, so it is connected long
            // before the first search.
            app.manage(bridge::start_engine(&handle));
            // Not resizable, and said in a way that is right on every window system. The
            // `resizable` setting of the configuration fixes the size to whatever the window
            // system happens to give first, which on Wayland is the size of a tile.
            if let Some(window) = handle.get_webview_window(WINDOW) {
                let size = tauri::LogicalSize::new(WIDTH, HEIGHT);
                let _ = window.set_min_size(Some(size));
                let _ = window.set_max_size(Some(size));
            }
            if options.show {
                for_setup.input(&handle, Input::Show, Instant::now());
            }
            let shared = for_setup.clone();
            let accept = listener.clone();
            std::thread::Builder::new()
                .name("launcher-accept".into())
                .spawn(move || {
                    let handler = move |request: LauncherRequest| {
                        let began = Instant::now();
                        answer(&handle, &shared, request, began)
                    };
                    control::serve(&accept, Arc::new(handler), CONNECTION_TIME);
                })?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .context("cannot create the launcher window")?;
    app.run(|_, _| {});
    Ok(())
}

fn answer(
    app: &AppHandle,
    shared: &Arc<Shared>,
    request: LauncherRequest,
    began: Instant,
) -> LauncherReply {
    let input = match request {
        LauncherRequest::Toggle => Input::Toggle,
        LauncherRequest::Show => Input::Show,
        LauncherRequest::Hide => Input::Hide,
        LauncherRequest::Quit => {
            let app = app.clone();
            // After the reply has been written.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                app.exit(0);
            });
            return LauncherReply::Done { visible: false };
        }
    };
    LauncherReply::Done {
        visible: shared.input(app, input, began),
    }
}
