//! Document commands: `spotcast documents setup` downloads the PDF library, which reads
//! the text of PDFs. Other documents need nothing to be downloaded.

use anyhow::Result;
use clap::{Args, Subcommand};
use spotcast_proto::Body;

use crate::client::{Client, NotRunning};
use crate::photos::{download_progress, model_store};

#[derive(Args)]
pub struct DocumentsArgs {
    #[command(subcommand)]
    pub command: DocumentsCommand,
}

#[derive(Subcommand)]
pub enum DocumentsCommand {
    /// Download the library that reads the text of PDFs (about 4 MB).
    Setup,
}

pub fn run(args: DocumentsArgs) -> Result<()> {
    match args.command {
        DocumentsCommand::Setup => setup(),
    }
}

fn setup() -> Result<()> {
    let store = model_store()?;
    let mut progress = download_progress();
    store.ensure_pdfium(&mut progress)?;
    // The library is installed by now, so telling the engine is a courtesy. If it cannot be
    // told, setup has still worked; a restart of the engine finds the library.
    let told = Client::connect().and_then(|mut client| client.call(Body::CheckModels));
    match told {
        Ok(_) => println!("PDF reading is ready. PDFs are being read."),
        Err(e) if e.downcast_ref::<NotRunning>().is_some() => {
            println!("PDF reading is ready. PDFs will be read when the engine starts.");
        }
        Err(e) => {
            println!("PDF reading is ready. PDFs will be read when the engine starts again.");
            eprintln!("note: the engine could not be told: {e:#}");
        }
    }
    Ok(())
}
