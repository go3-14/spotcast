//! Command-line client.

use clap::{CommandFactory, Parser};

/// Spotcast command-line client.
#[derive(Parser)]
#[command(
    name = "spotcast",
    version,
    about = "Command-line client for Spotcast."
)]
struct Cli {}

fn main() {
    if std::env::args_os().len() == 1 {
        Cli::command().print_help().expect("failed to print help");
        println!();
        return;
    }
    Cli::parse();
}
