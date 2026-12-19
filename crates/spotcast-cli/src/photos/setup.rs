//! `spotcast photos setup`: downloads the photo model and the text model, then tells a
//! running engine to look for them.

use anyhow::Result;
use spotcast_models::{PhotoModel, Precision, image_model_bytes, text_model_bytes};
use spotcast_proto::Body;

use super::{download_progress, model_store};
use crate::client::{Client, NotRunning};

const MODEL: PhotoModel = PhotoModel::Siglip2B16;
const PICTURE_PRECISION: Precision = Precision::Full;
const TEXT_PRECISION: Precision = Precision::Int8;

pub fn run() -> Result<()> {
    let picture = image_model_bytes(MODEL, PICTURE_PRECISION);
    let text = text_model_bytes(MODEL, TEXT_PRECISION);
    eprintln!(
        "Photo search needs about {} MB: the picture model ({} MB) and the text model ({} MB).",
        megabytes(picture + text),
        megabytes(picture),
        megabytes(text)
    );
    let store = model_store()?;
    let mut progress = download_progress();
    store.ensure_image(MODEL, PICTURE_PRECISION, &mut progress)?;
    store.ensure_text(MODEL, TEXT_PRECISION, &mut progress)?;
    match Client::connect() {
        Ok(mut client) => {
            client.call(Body::CheckModels)?;
            println!("Photo search is ready. Photos are being indexed.");
        }
        Err(e) if e.downcast_ref::<NotRunning>().is_some() => {
            println!("Photo search is ready. Photos will be indexed when the engine starts.");
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

fn megabytes(bytes: u64) -> u64 {
    bytes / 1_000_000
}
