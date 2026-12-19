//! What the page can ask of the engine link, and what the link tells the page. The logic is
//! in `engine`; this file only moves it across Tauri's event and command system.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use spotcast_platform::paths;
use spotcast_proto::{Body, ReplyBody};
use tauri::{AppHandle, Emitter, State};

use crate::engine::{Engine, REQUEST_TIME, ResultsEvent, Sink, StateEvent, request};
use crate::start::timing_enabled;

const WINDOW: &str = "launcher";

/// Sends what the link learns to the page.
pub struct PageSink(pub AppHandle);

impl Sink for PageSink {
    fn results(&self, event: ResultsEvent) {
        let _ = self.0.emit_to(WINDOW, "results", event);
    }

    fn state(&self, event: StateEvent) {
        let _ = self.0.emit_to(WINDOW, "engine-state", event);
    }
}

/// Where the engine listens. If that cannot be worked out, a path that never connects, so
/// the page shows "not running".
pub fn engine_socket() -> PathBuf {
    paths::socket_path().unwrap_or_else(|e| {
        eprintln!("spotcast-launcher: {e}");
        PathBuf::new()
    })
}

pub fn start_engine(app: &AppHandle) -> Engine {
    Engine::start(engine_socket(), Arc::new(PageSink(app.clone())))
}

#[tauri::command]
pub fn search(engine: State<'_, Engine>, query: String, generation: u32) {
    engine.search(query, generation);
}

#[tauri::command]
pub fn engine_state(engine: State<'_, Engine>) -> StateEvent {
    engine.state()
}

#[derive(Serialize)]
pub struct Info {
    /// The home folder, so the page can write `~`.
    home: Option<String>,
}

#[tauri::command]
pub fn launcher_info() -> Info {
    Info {
        home: paths::home_dir().map(|p| p.to_string_lossy().into_owned()),
    }
}

/// How long a change of excluded folders or an added folder may take. Both scan first, and the
/// engine answers only when the scan is done.
const SCAN_TIME: Duration = Duration::from_secs(120);

/// One request on a connection of its own, for commands that may be slow. Searches, `hello`
/// and `shutdown` are not for the page to send this way.
#[tauri::command]
pub async fn engine_request(body: Body) -> Result<ReplyBody, String> {
    if matches!(
        body,
        Body::Hello { .. } | Body::Search { .. } | Body::Shutdown
    ) {
        return Err("That request cannot be sent from here.".into());
    }
    let limit = match body {
        Body::ChangeSettings { .. } | Body::AddFolder { .. } => SCAN_TIME,
        _ => REQUEST_TIME,
    };
    let socket = engine_socket();
    tauri::async_runtime::spawn_blocking(move || request(&socket, body, limit))
        .await
        .map_err(|e| e.to_string())?
}

/// The page reports how long the first results of a search took to paint, from the key press
/// to the frame. Printed only when timing is on.
#[tauri::command]
pub fn results_painted(generation: u32, millis: f64) {
    if timing_enabled() {
        eprintln!("results gen={generation} painted_ms={millis:.1}");
    }
}
