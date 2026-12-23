use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Sqlite(rusqlite::Error),

    #[error("file error: {0}")]
    Io(#[from] std::io::Error),

    #[error(
        "the database is from a newer Spotcast (version {found}; this build supports {supported})"
    )]
    NewerDatabase { found: i64, supported: i64 },

    #[error("the file is not a Spotcast database")]
    NotSpotcast,

    #[error("{path} overlaps {existing}, which is already added")]
    FolderOverlap { path: String, existing: String },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid: {0}")]
    Invalid(String),

    #[error("the search was cancelled")]
    Cancelled,
}

impl From<rusqlite::Error> for Error {
    /// Every database error passes here, so damage and a full disk are noticed wherever
    /// they happen.
    fn from(e: rusqlite::Error) -> Self {
        crate::check::note(&e);
        Error::Sqlite(e)
    }
}

impl Error {
    pub(crate) fn invalid(msg: impl fmt::Display) -> Self {
        Error::Invalid(msg.to_string())
    }
}
