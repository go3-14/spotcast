use std::path::PathBuf;

/// Everything that can go wrong in this crate. Messages name the file involved.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("download of {url} failed: {message}")]
    Download { url: String, message: String },

    #[error(
        "{path} does not match its expected checksum (expected {expected}, got {actual}); the file was deleted"
    )]
    Checksum {
        path: PathBuf,
        expected: String,
        actual: String,
    },

    #[error("{path} is not a usable image: {message}")]
    Image { path: PathBuf, message: String },

    #[error("{path} is too large to decode safely: {message}")]
    ImageTooLarge { path: PathBuf, message: String },

    #[error("cannot load model file {path}: {message}")]
    ModelLoad { path: PathBuf, message: String },

    #[error("model {path} has an unexpected shape: {message}")]
    ModelShape { path: PathBuf, message: String },

    #[error("cannot load tokenizer {path}: {message}")]
    Tokenizer { path: PathBuf, message: String },

    #[error("inference with {path} failed: {message}")]
    Inference { path: PathBuf, message: String },

    #[error("the PDF library archive is not as expected: {message}")]
    Archive { message: String },

    #[error("{0}")]
    Unsupported(&'static str),

    #[error("could not find a user data directory; set SPOTCAST_MODELS_DIR")]
    NoDataDir,

    #[error("unknown {what} {value:?}")]
    Parse { what: &'static str, value: String },

    #[error("the model produced a vector that is not finite or has no length")]
    BadEmbedding,
}

pub type Result<T> = std::result::Result<T, Error>;
