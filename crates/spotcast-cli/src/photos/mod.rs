//! Photo commands: index a folder of photos, then search them by description.

mod index;
mod search;
mod store;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use spotcast_models::{ModelStore, Phase, PhotoModel, Precision, Progress};

#[derive(Args)]
pub struct PhotosArgs {
    #[command(subcommand)]
    pub command: PhotosCommand,
}

#[derive(Subcommand)]
pub enum PhotosCommand {
    /// Add the photos in a folder to the index, or refresh the ones that changed.
    Index(index::IndexArgs),
    /// Find the photos whose content best matches a description.
    Search(search::SearchArgs),
}

/// Options shared by `index` and `search`.
#[derive(Args)]
pub struct ModelArgs {
    /// Photo model: clip or siglip2.
    #[arg(long, value_parser = parse_model, default_value = "clip")]
    pub model: PhotoModel,
    /// Weights: full, or int8 (smaller download, less accurate).
    #[arg(long, value_parser = parse_precision, default_value = "full")]
    pub precision: Precision,
    /// CPU threads for the model. Default: available cores, at most 8.
    #[arg(long)]
    pub threads: Option<usize>,
    /// Index file. Default: one file per model and precision in the spotcast data folder.
    #[arg(long)]
    pub index: Option<PathBuf>,
}

fn parse_model(s: &str) -> std::result::Result<PhotoModel, String> {
    s.parse().map_err(|e: spotcast_models::Error| e.to_string())
}

fn parse_precision(s: &str) -> std::result::Result<Precision, String> {
    s.parse().map_err(|e: spotcast_models::Error| e.to_string())
}

pub fn run(args: PhotosArgs) -> Result<()> {
    match args.command {
        PhotosCommand::Index(args) => index::run(args),
        PhotosCommand::Search(args) => search::run(args),
    }
}

fn resolve_threads(requested: Option<usize>) -> Result<usize> {
    match requested {
        Some(0) => bail!("--threads must be at least 1"),
        Some(n) => Ok(n),
        None => Ok(std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8)),
    }
}

fn index_path(args: &ModelArgs) -> Result<PathBuf> {
    if let Some(path) = &args.index {
        return Ok(path.clone());
    }
    let dirs = directories::BaseDirs::new()
        .context("cannot find the user data folder; pass --index FILE")?;
    Ok(dirs
        .data_dir()
        .join("spotcast")
        .join(format!("photos-{}-{}.db", args.model, args.precision)))
}

fn model_store() -> Result<ModelStore> {
    Ok(ModelStore::default_location()?)
}

/// Prints each download file once, then its percentage at most once a second.
fn download_progress() -> impl FnMut(Progress) {
    let mut current: Option<(String, Phase)> = None;
    let mut last = Instant::now();
    move |p: Progress| {
        let label = match p.phase {
            Phase::Downloading => "downloading",
            Phase::Verifying => "verifying",
        };
        let key = (p.file.clone(), p.phase);
        if current.as_ref() != Some(&key) {
            eprintln!("{label} {} ({:.1} MB)", p.file, p.total as f64 / 1e6);
            current = Some(key);
            last = Instant::now();
        } else if p.done < p.total && last.elapsed() >= Duration::from_secs(1) {
            let pct = (p.done * 100).checked_div(p.total).unwrap_or(100);
            eprintln!("  {pct}%");
            last = Instant::now();
        }
    }
}

/// Makes control characters visible, so a file name cannot send terminal codes.
pub fn escape_control(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}
