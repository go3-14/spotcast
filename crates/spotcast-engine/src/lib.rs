//! The Spotcast engine: a background service that keeps the index and answers clients
//! over a local socket. `spotcastd` is a thin program around `Engine`.

pub mod apps;
mod conn;
mod engine;
pub mod image_text;
mod merge;
pub mod passage_embed;
pub mod passage_index;
pub mod passage_model;
pub mod passage_tokens;
pub mod pdf;
pub mod photo_index;
mod photo_query;
pub mod photos;
mod preview;
mod progress;
pub mod query_model;
mod ranking;
mod requests;
mod resolve;
mod scanned_pdf;
mod search;
mod settings_api;
mod shared;
mod similar;
#[cfg(all(test, unix))]
#[path = "../../../test-support/script.rs"]
mod test_script;

use std::fmt;
use std::path::PathBuf;

pub use engine::{Engine, Sources};
pub use merge::{Merged, merge, parts};
pub use shared::ShutdownHandle;

/// Where the engine keeps its files.
#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub socket_path: PathBuf,
    /// Make the socket's folder private (mode 0700). Off when the user chose the socket
    /// path, because that folder may be shared with other things.
    pub private_socket_dir: bool,
    /// Where the models are. None means the default location. Tests must give an empty
    /// folder, so that a developer's installed models do not change their results.
    pub models_dir: Option<PathBuf>,
    /// The home folder, for `in:~/...` filters. None if there is none. Tests set it.
    pub home_dir: Option<PathBuf>,
}

impl Config {
    /// The usual places, or the ones in `SPOTCAST_DATA_DIR` and `SPOTCAST_SOCKET`.
    pub fn from_env() -> Result<Self, spotcast_platform::paths::PathError> {
        Ok(Self {
            data_dir: spotcast_platform::paths::data_dir()?,
            socket_path: spotcast_platform::paths::socket_path()?,
            private_socket_dir: spotcast_platform::paths::socket_is_default(),
            models_dir: None,
            home_dir: spotcast_platform::paths::home_dir(),
        })
    }
}

#[derive(Debug)]
pub enum StartError {
    /// Another engine holds the lock.
    AlreadyRunning,
    Other(String),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::AlreadyRunning => write!(f, "Spotcast is already running."),
            StartError::Other(text) => write!(f, "{text}"),
        }
    }
}

impl std::error::Error for StartError {}

impl From<std::io::Error> for StartError {
    fn from(e: std::io::Error) -> Self {
        StartError::Other(e.to_string())
    }
}

impl From<spotcast_platform::instance::LockError> for StartError {
    fn from(e: spotcast_platform::instance::LockError) -> Self {
        match e {
            spotcast_platform::instance::LockError::AlreadyRunning => StartError::AlreadyRunning,
            spotcast_platform::instance::LockError::Other(text) => StartError::Other(text),
        }
    }
}

impl From<spotcast_core::Error> for StartError {
    fn from(e: spotcast_core::Error) -> Self {
        StartError::Other(e.to_string())
    }
}
