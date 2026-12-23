//! The `spotcastd` program.

use std::process::ExitCode;

use spotcast_engine::{Config, Engine, ShutdownHandle, StartError};

/// Exit code when another engine is running.
const EXIT_ALREADY_RUNNING: u8 = 3;

fn main() -> ExitCode {
    // The PDF reader runs as this program's child. It is handled first, before any
    // configuration or signal handling. See decision 14 in DECISIONS.md.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|arg| {
        arg == spotcast_engine::pdf::FLAG || arg == spotcast_engine::pdf::RENDER_FLAG
    }) {
        outlive_stop_signals();
    }
    if args
        .get(1)
        .is_some_and(|arg| arg == spotcast_engine::pdf::FLAG)
    {
        return match args.get(2) {
            Some(library) => spotcast_engine::pdf::child::run(library),
            None => ExitCode::FAILURE,
        };
    }
    // Drawing one page of a PDF for OCR is the same kind of child. See `pdf/render.rs`.
    if args
        .get(1)
        .is_some_and(|arg| arg == spotcast_engine::pdf::RENDER_FLAG)
    {
        return match args.get(2) {
            Some(library) => spotcast_engine::pdf::child::render(library),
            None => ExitCode::FAILURE,
        };
    }
    // First, before any thread starts. See DECISIONS.md, decision 11.
    spotcast_platform::memory::return_freed_memory_to_system();
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(e) => {
            eprintln!("spotcastd: {e}");
            return ExitCode::FAILURE;
        }
    };
    let shutdown = ShutdownHandle::new();
    if let Err(e) = stop_on_signals(&shutdown) {
        eprintln!("spotcastd: cannot listen for stop signals: {e}");
        return ExitCode::FAILURE;
    }
    match Engine::start(config, shutdown.clone()) {
        Ok(engine) => {
            shutdown.wait();
            engine.stop();
            ExitCode::SUCCESS
        }
        Err(StartError::AlreadyRunning) => {
            eprintln!("Spotcast is already running.");
            ExitCode::from(EXIT_ALREADY_RUNNING)
        }
        Err(e) => {
            eprintln!("spotcastd: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `systemctl stop` and Ctrl-C signal the PDF children too. A child that died of that would
/// have its file marked as unreadable, so it goes on and the engine waits for its answer.
/// The engine still kills a child that takes too long.
#[cfg(unix)]
fn outlive_stop_signals() {
    use signal_hook::consts::{SIGINT, SIGTERM};
    for signal in [SIGTERM, SIGINT] {
        // Catching the signal is what matters; the flag is never read.
        let _ = signal_hook::flag::register(signal, Default::default());
    }
}

#[cfg(not(unix))]
fn outlive_stop_signals() {}

#[cfg(unix)]
fn stop_on_signals(shutdown: &ShutdownHandle) -> std::io::Result<()> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT])?;
    let shutdown = shutdown.clone();
    std::thread::Builder::new()
        .name("spotcast-signals".into())
        .spawn(move || {
            if signals.forever().next().is_some() {
                shutdown.trigger();
            }
        })?;
    Ok(())
}

#[cfg(not(unix))]
fn stop_on_signals(_shutdown: &ShutdownHandle) -> std::io::Result<()> {
    Ok(())
}
