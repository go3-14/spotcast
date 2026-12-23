//! Messages between the engine and its clients.
//!
//! One JSON object per line, in UTF-8. A request line is at most `MAX_REQUEST_BYTES`.
//! The client picks the `id` of a request, and every reply to it carries the same `id`.
//! Fields this version does not know are ignored, so old and new versions can talk.

pub mod launcher;
mod lines;
mod preview;
mod reply;
mod request;

pub use lines::{Line, read_line};
pub use preview::{DEFAULT_PREVIEW_PX, MAX_PREVIEW_PX, MIN_PREVIEW_PX, Preview, PreviewContent};

pub use reply::{
    AppItem, FailureInfo, FileRef, FolderInfo, ImageTextStatus, IndexStatus, KindProgress,
    MeaningStatus, Part, PdfStatus, PhotoStatus, ProgressInfo, Reason, Reply, ReplyBody,
    ResultItem, SettingsInfo, StatusInfo, error_code,
};
pub use request::{Body, Request, RequestError, parse_request};

use serde::Serialize;

/// The version of these messages. It goes up when a change would break old clients.
pub const PROTOCOL: u32 = 1;

/// The longest request line, without its newline.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_SEARCH_LIMIT: u32 = 200;
pub const MAX_FAILURES_LIMIT: u32 = 1000;

/// A message as one line, newline included.
pub fn encode_line<T: Serialize>(message: &T) -> Vec<u8> {
    // Our messages hold only strings, numbers and lists, which always serialize.
    let mut line = serde_json::to_vec(message).unwrap_or_else(|_| b"{}".to_vec());
    line.push(b'\n');
    line
}

/// Reads one reply line.
pub fn parse_reply(line: &[u8]) -> Result<Reply, serde_json::Error> {
    serde_json::from_slice(line)
}
