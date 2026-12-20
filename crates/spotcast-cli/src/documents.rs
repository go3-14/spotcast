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
    match Client::connect() {
        Ok(mut client) => {
            client.call(Body::CheckModels)?;
            println!("PDF reading is ready. PDFs are being read.");
        }
        Err(e) if e.downcast_ref::<NotRunning>().is_some() => {
            println!("PDF reading is ready. PDFs will be read when the engine starts.");
        }
        Err(e) => return Err(e),
    }
    Ok(())
}
