//! The launcher window. The window is created hidden and kept alive, so showing it is only
//! a map call. Other programs ask for it over a socket (see `control`).

// No console window on Windows.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod bridge;
mod control;
mod engine;
mod machine;
mod start;
mod suggest;
mod window;

use std::process::ExitCode;

fn main() -> ExitCode {
    let options = match start::Options::from_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("spotcast-launcher: {message}");
            return ExitCode::from(2);
        }
    };
    match start::run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("spotcast-launcher: {e:#}");
            ExitCode::FAILURE
        }
    }
}
