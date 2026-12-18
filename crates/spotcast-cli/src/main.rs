//! Command-line client.

mod photos;

use std::io::ErrorKind;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};

/// Spotcast command-line client.
#[derive(Parser)]
#[command(
    name = "spotcast",
    version,
    about = "Command-line client for Spotcast."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Index and search photos by description.
    Photos(photos::PhotosArgs),
}

fn main() -> ExitCode {
    if std::env::args_os().len() == 1 {
        Cli::command().print_help().expect("failed to print help");
        println!();
        return ExitCode::SUCCESS;
    }
    let cli = Cli::parse();
    let result = match cli.command {
        None => {
            Cli::command().print_help().expect("failed to print help");
            println!();
            Ok(())
        }
        Some(Command::Photos(args)) => photos::run(args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // `spotcast ... | head -1` closes the pipe early; that is not an error.
        Err(e) if is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn is_broken_pipe(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == ErrorKind::BrokenPipe)
    })
}
