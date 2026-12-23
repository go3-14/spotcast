//! Command-line client.

mod client;
mod documents;
mod engine_cmds;
mod launcher_cmds;
mod ocr;
mod photos;
mod render;
#[cfg(all(test, unix))]
#[path = "../../../test-support/script.rs"]
mod test_script;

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
    /// Read the text of PDFs: download the library that reads them.
    Documents(documents::DocumentsArgs),
    /// Read the text in pictures and scans: download the reader that does it.
    Ocr(ocr::OcrArgs),
    /// Find files by name or by what is inside them.
    Search(engine_cmds::SearchArgs),
    /// Find photos that look like a photo.
    Similar(engine_cmds::SimilarArgs),
    /// Say what the engine is doing.
    Status(engine_cmds::StatusArgs),
    /// Choose the folders that are searched.
    Folders {
        #[command(subcommand)]
        command: engine_cmds::FoldersCommand,
    },
    /// Scan the folders again now.
    Rescan(engine_cmds::RescanArgs),
    /// Stop reading the text of files for now.
    Pause,
    /// Go on reading the text of files.
    Resume,
    /// Show or change the settings: what is read, battery use and folders left out.
    Settings(engine_cmds::SettingsArgs),
    /// Show files whose text could not be read.
    Failures,
    /// Try the files that failed again.
    Retry,
    /// Show the launcher window, or hide it if it is shown. Starts it if it is not running.
    Toggle,
    /// Start the engine at login.
    Service {
        #[command(subcommand)]
        command: engine_cmds::ServiceCommand,
    },
}

/// Exit code when the engine is not running.
const EXIT_NOT_RUNNING: u8 = 2;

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
        Some(Command::Documents(args)) => documents::run(args),
        Some(Command::Ocr(args)) => ocr::run(args),
        Some(Command::Search(args)) => engine_cmds::search(args),
        Some(Command::Similar(args)) => engine_cmds::similar(args),
        Some(Command::Status(args)) => engine_cmds::status(args),
        Some(Command::Folders { command }) => engine_cmds::folders(command),
        Some(Command::Rescan(args)) => engine_cmds::rescan(args),
        Some(Command::Pause) => engine_cmds::pause(),
        Some(Command::Resume) => engine_cmds::resume(),
        Some(Command::Settings(args)) => engine_cmds::settings(args),
        Some(Command::Failures) => engine_cmds::failures(),
        Some(Command::Retry) => engine_cmds::retry(),
        Some(Command::Toggle) => launcher_cmds::toggle(),
        Some(Command::Service { command }) => engine_cmds::service(command),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // `spotcast ... | head -1` closes the pipe early; that is not an error.
        Err(e) if is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) if e.downcast_ref::<client::NotRunning>().is_some() => {
            eprintln!("{e}");
            ExitCode::from(EXIT_NOT_RUNNING)
        }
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
