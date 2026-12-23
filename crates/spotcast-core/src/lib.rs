//! Storage, scanning, extraction, search and ranking.

pub mod apps;
pub mod check;
pub mod db;
pub mod documents;
pub mod embed;
pub mod error;
pub mod files;
pub mod filters;
pub mod folders;
pub mod image_text;
pub mod jobs;
pub mod keywords;
pub mod names;
pub mod office;
pub mod passages;
pub mod photos;
pub mod policy;
pub mod queue;
pub mod scan;
pub mod scanned;
pub mod settings;
pub mod text;
pub mod usage;
pub mod user_settings;
pub mod vector_search;
pub mod vectors;
pub mod watch;

pub use db::Database;
pub use error::{Error, Result};
pub use files::{ChangeSink, FileChange, FileEntry, FileKind};
pub use folders::{Folder, FolderState};
pub use jobs::JobKind;
pub use queue::{
    Clock, FailedJob, Gates, IndexState, JobError, JobHandler, MEGABYTE, MIN_LIMIT_MB, PowerSource,
    Progress, Queue, QueueStatus, SaveFn, Step, SystemClock, Worker, bytes_for_mb,
};
