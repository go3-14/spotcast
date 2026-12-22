//! ONNX models for images, text and OCR.
//!
//! This crate currently holds the two photo-search models, CLIP ViT-B/32 and
//! SigLIP2 B/16. Text and pictures are embedded into one shared space, so a
//! description can be compared with a photo by cosine similarity.

mod catalog;
mod decode;
mod embedding;
mod encoder;
mod error;
mod ocr;
mod passage_encoder;
mod pdfium;
mod preprocess;
mod store;
mod tokens;

use std::fmt;
use std::str::FromStr;

pub use decode::{
    MAX_ALLOC, MAX_DIMENSION, MAX_FILE_BYTES, THUMBNAIL_QUALITY, decode_photo, decode_photo_bytes,
    make_thumbnail, read_photo,
};
pub use embedding::Embedding;
pub use encoder::{ImageEncoder, TextEncoder, preferred_batch_size};
pub use error::{Error, Result};
pub use image;
pub use image::RgbImage;
pub use ocr::OcrReader;
pub use passage_encoder::{PassageEncoder, PassageModel, TextRole};
pub use preprocess::{INPUT_SIZE, preprocess_image};
pub use store::{
    ImageFiles, ModelStore, OcrFiles, PassageModelFiles, Phase, Progress, TextFiles,
    image_model_bytes, ocr_model_bytes, passage_model_bytes, text_model_bytes,
};
pub use tokens::HfTokenCounter;

/// The two photo-search models under comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhotoModel {
    ClipVitB32,
    Siglip2B16,
}

impl fmt::Display for PhotoModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ClipVitB32 => "clip",
            Self::Siglip2B16 => "siglip2",
        })
    }
}

impl FromStr for PhotoModel {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "clip" => Ok(Self::ClipVitB32),
            "siglip2" => Ok(Self::Siglip2B16),
            _ => Err(Error::Parse {
                what: "photo model (expected \"clip\" or \"siglip2\")",
                value: s.to_string(),
            }),
        }
    }
}

/// The two OCR models: PP-OCRv6 tiny (faster, smaller) and small (more accurate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OcrModel {
    PpOcrV6Tiny,
    PpOcrV6Small,
}

impl fmt::Display for OcrModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PpOcrV6Tiny => "ocr-tiny",
            Self::PpOcrV6Small => "ocr-small",
        })
    }
}

/// Full-precision or 8-bit quantised weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Precision {
    Full,
    Int8,
}

impl fmt::Display for Precision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Full => "full",
            Self::Int8 => "int8",
        })
    }
}

impl FromStr for Precision {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "full" => Ok(Self::Full),
            "int8" => Ok(Self::Int8),
            _ => Err(Error::Parse {
                what: "precision (expected \"full\" or \"int8\")",
                value: s.to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for m in [PhotoModel::ClipVitB32, PhotoModel::Siglip2B16] {
            assert_eq!(m.to_string().parse::<PhotoModel>().unwrap(), m);
        }
        for p in [Precision::Full, Precision::Int8] {
            assert_eq!(p.to_string().parse::<Precision>().unwrap(), p);
        }
        assert!("nope".parse::<PhotoModel>().is_err());
        assert!("fp16".parse::<Precision>().is_err());
    }
}
