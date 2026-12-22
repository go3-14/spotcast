//! Document commands. `spotcast documents setup` downloads what reads documents: the PDF
//! library (about 4 MB), and the text model (about 24 MB) that finds passages by meaning.
//! Other documents need nothing to be downloaded.

use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use spotcast_models::{PassageModel, Precision, passage_model_bytes};
use spotcast_proto::Body;

use crate::client::{Client, NotRunning};
use crate::photos::{download_progress, model_store};

const TEXT_MODEL: PassageModel = PassageModel::MiniLmL6;
const TEXT_PRECISION: Precision = Precision::Int8;

#[derive(Args)]
pub struct DocumentsArgs {
    #[command(subcommand)]
    pub command: DocumentsCommand,
}

#[derive(Subcommand)]
pub enum DocumentsCommand {
    /// Download what reads documents: the PDF library (about 4 MB) and the text model for
    /// meaning search (about 24 MB). Both are tried; if one fails, the other is still kept.
    Setup,
}

pub fn run(args: DocumentsArgs) -> Result<()> {
    match args.command {
        DocumentsCommand::Setup => setup(),
    }
}

fn setup() -> Result<()> {
    eprintln!(
        "Document setup downloads the PDF library (about 4 MB) and the text model ({} MB).",
        megabytes(passage_model_bytes(TEXT_MODEL, TEXT_PRECISION)),
    );
    let store = model_store()?;
    let mut progress = download_progress();
    // Both are tried, so a failure of one does not stop the other.
    let pdf = store.ensure_pdfium(&mut progress);
    let text = store.ensure_passage_model(TEXT_MODEL, TEXT_PRECISION, &mut progress);

    let mut failed = Vec::new();
    if let Err(e) = &pdf {
        eprintln!("The PDF library could not be downloaded: {e:#}");
        failed.push("the PDF library");
    }
    if let Err(e) = &text {
        eprintln!("The text model could not be downloaded: {e:#}");
        failed.push("the text model");
    }

    // Whatever is on disk now is known to the engine. If the engine cannot be told, setup
    // has still worked: a restart of the engine finds the files.
    let told = Client::connect().and_then(|mut client| client.call(Body::CheckModels));
    if pdf.is_ok() {
        println!("PDF reading is ready.");
    }
    if text.is_ok() {
        println!("Meaning search model is ready.");
    }
    match told {
        Ok(_) => println!("The engine has been told and picks them up now."),
        Err(e) if e.downcast_ref::<NotRunning>().is_some() => {
            println!("The engine is not running. It will use them when it starts.");
        }
        Err(e) => {
            println!("The engine will use them when it starts again.");
            eprintln!("note: the engine could not be told: {e:#}");
        }
    }

    if failed.is_empty() {
        Ok(())
    } else {
        bail!(
            "setup did not finish: {} could not be downloaded. Run `spotcast documents setup` again.",
            failed.join(" and ")
        )
    }
}

fn megabytes(bytes: u64) -> u64 {
    bytes / 1_000_000
}
