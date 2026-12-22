//! OCR commands. `spotcast ocr setup` downloads the reader of text in pictures (about 31 MB).
//! Nothing is read until a folder has text in its pictures switched on.

use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use spotcast_models::{OcrModel, ocr_model_bytes};
use spotcast_proto::{Body, ReplyBody};

use crate::client::{Client, NotRunning};
use crate::photos::{download_progress, model_store};

const READER: OcrModel = OcrModel::PpOcrV6Small;

#[derive(Args)]
pub struct OcrArgs {
    #[command(subcommand)]
    pub command: OcrCommand,
}

#[derive(Subcommand)]
pub enum OcrCommand {
    /// Download the reader of text in pictures and scanned pages (about 31 MB). They are read
    /// only in the folders that have text in pictures switched on.
    Setup,
}

pub fn run(args: OcrArgs) -> Result<()> {
    match args.command {
        OcrCommand::Setup => setup(),
    }
}

fn setup() -> Result<()> {
    eprintln!(
        "Text in pictures setup downloads the reader (about {} MB).",
        megabytes(ocr_model_bytes(READER)),
    );
    let store = model_store()?;
    let mut progress = download_progress();
    let reader = store.ensure_ocr(READER, &mut progress);
    if let Err(e) = &reader {
        eprintln!("The reader could not be downloaded: {e:#}");
        bail!("setup did not finish. Run `spotcast ocr setup` again.");
    }
    println!("Text in pictures reader is ready.");

    // Whatever is on disk now is known to the engine. If the engine cannot be told, setup
    // has still worked: a restart of the engine finds the files. Windows has no engine
    // socket, so there the engine is reported as not running.
    let told = tell_engine();
    match &told {
        Ok(_) => println!("The engine has been told and picks it up now."),
        Err(e) if e.downcast_ref::<NotRunning>().is_some() => {
            println!("The engine is not running. It will use the reader when it starts.");
        }
        Err(e) => {
            println!("The engine will use the reader when it starts again.");
            eprintln!("note: the engine could not be told: {e:#}");
        }
    }

    // Pictures are read only where the setting is on. Say how to turn it on, unless a
    // folder has it on already.
    let line = switch_on_line(&told);
    if !line.is_empty() {
        println!("{line}");
    }
    Ok(())
}

/// Tells a running engine about the files. Gives whether a folder has text in its pictures
/// switched on.
fn tell_engine() -> Result<bool> {
    let mut client = Client::connect()?;
    client.call(Body::CheckModels)?;
    let ReplyBody::Folders { folders } = client.call(Body::Folders)? else {
        bail!("the engine gave an unexpected answer");
    };
    Ok(folders.iter().any(|f| f.read_images))
}

/// The line that ends setup: what is known about the folders, and how to switch one on. It says
/// that no folder has it on only when the engine said so; if the engine could not be asked, it
/// does not claim to know.
pub fn switch_on_line(told: &Result<bool>) -> &'static str {
    match told {
        Ok(true) => "",
        Ok(false) => {
            "No folder reads the text in its pictures yet. Turn it on for a folder with `spotcast folders read-images <PATH> on`."
        }
        Err(_) => {
            "Pictures are read only in folders where this is on. Turn it on with `spotcast folders read-images <PATH> on`."
        }
    }
}

fn megabytes(bytes: u64) -> u64 {
    bytes / 1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_on_needs_no_line() {
        assert_eq!(switch_on_line(&Ok(true)), "");
    }

    #[test]
    fn no_folder_on_says_so_and_how_to_switch_one_on() {
        let line = switch_on_line(&Ok(false));
        assert!(
            line.starts_with("No folder reads the text in its pictures yet."),
            "{line}"
        );
        assert!(
            line.contains("spotcast folders read-images <PATH> on"),
            "{line}"
        );
    }

    #[test]
    fn when_the_engine_could_not_be_asked_it_claims_nothing_about_folders() {
        let line = switch_on_line(&Err(anyhow::anyhow!("no engine")));
        assert!(!line.contains("No folder"), "{line}");
        assert!(!line.contains("yet"), "{line}");
        assert!(
            line.contains("spotcast folders read-images <PATH> on"),
            "{line}"
        );
    }

    #[test]
    fn the_size_is_shown_in_whole_megabytes() {
        assert_eq!(megabytes(31_400_000), 31);
    }
}
