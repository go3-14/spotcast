//! Storage, scanning, extraction, search and ranking.

pub mod apps;
pub mod db;
pub mod error;
pub mod files;
pub mod filters;
pub mod folders;
pub mod jobs;
pub mod keywords;
pub mod names;
pub mod photos;
pub mod policy;
pub mod queue;
pub mod scan;
pub mod settings;
pub mod text;
pub mod usage;
pub mod vector_search;
pub mod vectors;
pub mod watch;

pub use db::Database;
pub use error::{Error, Result};
pub use files::{ChangeSink, FileChange, FileEntry, FileKind};
pub use folders::{Folder, FolderState};
pub use jobs::JobKind;
pub use queue::{
    Clock, FailedJob, JobError, JobHandler, PowerSource, Queue, QueueStatus, SaveFn, Step,
    SystemClock, Worker,
};
