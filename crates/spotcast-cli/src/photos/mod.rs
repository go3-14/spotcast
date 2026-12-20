//! Photo commands: index a folder of photos, then search them by description.

mod index;
mod search;
mod setup;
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
    /// Download the models that photo search needs.
    Setup,
}

/// Options shared by `index` and `search`.
#[derive(Args)]
pub struct ModelArgs {
    /// Photo model: siglip2 or clip.
    #[arg(long, value_parser = parse_model, default_value = "siglip2")]
    pub model: PhotoModel,
    /// Weights for the photos: full, or int8. With siglip2, int8 finds far fewer
    /// correct photos.
    #[arg(long, value_parser = parse_precision, default_value = "full")]
    pub photo_precision: Precision,
    /// CPU threads for the model. Default: available cores, at most 8.
    #[arg(long)]
    pub threads: Option<usize>,
    /// Index file. Default: one file per model and photo precision in the spotcast data folder.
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
        PhotosCommand::Setup => setup::run(),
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
        .join(index_file_name(args.model, args.photo_precision)))
}

/// The default index file name for a photo model and photo precision.
pub fn index_file_name(model: PhotoModel, photo_precision: Precision) -> String {
    format!("photos-{model}-{photo_precision}.db")
}

/// Text weights used when `--text-precision` is not given. For siglip2 the int8 text
/// model is 283 MB against 1.1 GB for full, and int8 costs little accuracy. For clip
/// the int8 text model loses about 7 points of recall@10, so it keeps full.
pub fn default_text_precision(model: PhotoModel) -> Precision {
    match model {
        PhotoModel::Siglip2B16 => Precision::Int8,
        PhotoModel::ClipVitB32 => Precision::Full,
    }
}

/// The one-line warning for a photo precision that finds far fewer correct photos.
pub fn int8_photo_warning(model: PhotoModel, photo_precision: Precision) -> Option<&'static str> {
    (model == PhotoModel::Siglip2B16 && photo_precision == Precision::Int8).then_some(
        "warning: siglip2 with int8 photos finds far fewer correct photos than full photos (about 22 points lower recall@10 on our test set); use --photo-precision full",
    )
}

/// Prints the int8 warning, if it applies.
pub fn warn_about_photo_precision(model: PhotoModel, photo_precision: Precision) {
    if let Some(line) = int8_photo_warning(model, photo_precision) {
        eprintln!("{line}");
    }
}

pub(crate) fn model_store() -> Result<ModelStore> {
    Ok(ModelStore::default_location()?)
}

/// Prints each download file once, then its percentage at most once a second.
pub(crate) fn download_progress() -> impl FnMut(Progress) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_index_names_include_model_and_photo_precision() {
        assert_eq!(
            index_file_name(PhotoModel::Siglip2B16, Precision::Full),
            "photos-siglip2-full.db"
        );
        assert_eq!(
            index_file_name(PhotoModel::ClipVitB32, Precision::Int8),
            "photos-clip-int8.db"
        );
    }

    #[test]
    fn text_precision_defaults_follow_the_model() {
        assert_eq!(
            default_text_precision(PhotoModel::Siglip2B16),
            Precision::Int8
        );
        assert_eq!(
            default_text_precision(PhotoModel::ClipVitB32),
            Precision::Full
        );
    }

    #[test]
    fn only_siglip2_with_int8_photos_warns() {
        assert!(int8_photo_warning(PhotoModel::Siglip2B16, Precision::Int8).is_some());
        assert!(int8_photo_warning(PhotoModel::Siglip2B16, Precision::Full).is_none());
        assert!(int8_photo_warning(PhotoModel::ClipVitB32, Precision::Int8).is_none());
    }

    #[test]
    fn the_warning_is_one_line() {
        let line = int8_photo_warning(PhotoModel::Siglip2B16, Precision::Int8).unwrap();
        assert!(!line.contains('\n'));
        assert!(line.contains("finds far fewer correct photos"));
    }
}
