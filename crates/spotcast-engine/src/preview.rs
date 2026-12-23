//! Previews and thumbnails for the launcher's preview pane. Text comes from the index, so
//! the file is never read for it. A photo is decoded from disk, at most two at a time. See
//! "Messages" in `docs/ENGINE.md`.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use base64::Engine as _;
use rusqlite::{Connection, OptionalExtension};
use spotcast_core::documents::TextFormat;
use spotcast_core::files::{FileEntry, FileKind};
use spotcast_core::{Error, photos, policy};
use spotcast_models::{MAX_FILE_BYTES, decode_photo_bytes, make_thumbnail};
use spotcast_proto::{
    DEFAULT_PREVIEW_PX, MAX_PREVIEW_PX, MIN_PREVIEW_PX, Preview, PreviewContent, ReplyBody,
    error_code,
};

use crate::requests::ApiError;
use crate::resolve;
use crate::shared::Shared;

/// The most text a preview holds, in bytes.
const TEXT_BYTES: usize = 16 * 1024;
/// Lines shown before the line asked for, at most.
const LINES_BEFORE: u32 = 5;
/// Photos decoded at once in the whole engine. Others wait for a turn.
const MAX_DECODES: usize = 2;

const GONE: &str = "This file is no longer on disk.";
const REPLACED: &str = "This file has been replaced, so its contents are not read.";
const CANNOT_SHOW: &str = "This photo cannot be shown.";
const NO_PREVIEW: &str = "No preview for this kind of file.";
const NEVER_READ: &str = "The contents of this file are never read.";
const NOT_READ_YET: &str = "The text has not been read yet.";
const CANNOT_READ_TEXT: &str = "The text of this file could not be read.";
const NO_TEXT: &str = "No text was found in this file.";

/// Counts the photo decodes that run. A decode waits while `MAX_DECODES` are running.
struct Gate {
    running: Mutex<usize>,
    free: Condvar,
}

static DECODES: Gate = Gate::new();

/// A place in a gate. It is given back when it is dropped.
struct Slot<'a> {
    gate: &'a Gate,
}

impl Gate {
    const fn new() -> Self {
        Self {
            running: Mutex::new(0),
            free: Condvar::new(),
        }
    }

    fn enter(&self) -> Slot<'_> {
        let mut running = lock(&self.running);
        while *running >= MAX_DECODES {
            running = self
                .free
                .wait(running)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *running += 1;
        Slot { gate: self }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *lock(&self.gate.running) -= 1;
        self.gate.free.notify_one();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The stored thumbnail of an indexed photo, as base64.
pub(crate) fn thumbnail(shared: &Shared, file_id: i64, path: &str) -> Result<ReplyBody, ApiError> {
    let file = resolve::indexed_file(&shared.db, file_id, path)?;
    let conn = shared.db.reader()?;
    let jpeg = stored_thumbnail(&conn, &file)?.ok_or_else(|| {
        ApiError::new(error_code::NOT_FOUND, "this photo has no stored thumbnail")
    })?;
    Ok(ReplyBody::Thumbnail {
        jpeg: base64::engine::general_purpose::STANDARD.encode(jpeg),
    })
}

/// What the preview pane shows for an indexed file. `page` starts the text of a document at
/// that page or slide; `line` starts the text of a plain file.
pub(crate) fn preview(
    shared: &Shared,
    file_id: i64,
    path: &str,
    line: Option<u32>,
    page: Option<u32>,
    max_px: Option<u32>,
) -> Result<ReplyBody, ApiError> {
    let max_px = max_px.unwrap_or(DEFAULT_PREVIEW_PX);
    if !(MIN_PREVIEW_PX..=MAX_PREVIEW_PX).contains(&max_px) {
        return Err(ApiError::new(
            error_code::INVALID,
            format!("the size must be from {MIN_PREVIEW_PX} to {MAX_PREVIEW_PX} pixels"),
        ));
    }
    let file = resolve::indexed_file(&shared.db, file_id, path)?;
    let conn = shared.db.reader()?;
    let exists = fs::symlink_metadata(&file.path).is_ok();
    let content = if !readable(&file) {
        none(NEVER_READ)
    } else {
        match file.kind {
            FileKind::Text | FileKind::Markdown | FileKind::Code => {
                text_content(&conn, &file, line)?
            }
            FileKind::Pdf | FileKind::Document | FileKind::Presentation => {
                document_content(&conn, &file, page)?
            }
            FileKind::Image if photos::is_candidate(&file.name) => {
                image_content(&conn, &file, max_px, exists)?
            }
            _ => none(NO_PREVIEW),
        }
    };
    Ok(ReplyBody::Preview {
        preview: Preview {
            file_id: file.id,
            path: file.path.clone(),
            name: file.name.clone(),
            kind: file.kind.as_str().to_string(),
            size: file.size,
            modified: file.mtime_ns.div_euclid(1_000_000_000),
            exists,
            content,
        },
    })
}

/// False for files whose contents must never be read. The same rule as the indexer's.
fn readable(file: &FileEntry) -> bool {
    policy::may_read_contents(&file.name) && !policy::is_sensitive_path(Path::new(&file.path))
}

fn none(reason: &str) -> PreviewContent {
    PreviewContent::None {
        reason: reason.to_string(),
    }
}

fn db_error(e: rusqlite::Error) -> ApiError {
    ApiError::from(Error::from(e))
}

/// The text from the stored sections. The file itself is not read.
fn text_content(
    conn: &Connection,
    file: &FileEntry,
    line: Option<u32>,
) -> Result<PreviewContent, ApiError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT text FROM sections WHERE file_id = ?1 ORDER BY coalesce(page, 0), ord",
        )
        .map_err(db_error)?;
    let mut full = String::new();
    for text in stmt
        .query_map([file.id], |row| row.get::<_, String>(0))
        .map_err(db_error)?
    {
        full.push_str(&text.map_err(db_error)?);
    }
    if full.is_empty() {
        return unread_text(conn, file, none(NO_TEXT));
    }
    let (first_line, text, truncated) = text_window(&full, line);
    Ok(PreviewContent::Text {
        text,
        first_line,
        truncated,
    })
}

/// The reason there is no text to show: the job is still to run, it failed, or the file
/// has no job because it is empty. `no_job` is the reason for a file that has a job and no
/// text, and for one that was never read.
fn unread_text(
    conn: &Connection,
    file: &FileEntry,
    no_job: PreviewContent,
) -> Result<PreviewContent, ApiError> {
    Ok(match text_job_state(conn, file.id)?.as_deref() {
        Some("queued" | "running") => none(NOT_READ_YET),
        Some(_) => none(CANNOT_READ_TEXT),
        // An empty file has no job, because there is nothing to read.
        None if file.size == 0 => PreviewContent::Text {
            text: String::new(),
            first_line: 1,
            truncated: false,
        },
        None => no_job,
    })
}

/// The text of a PDF, presentation or document, from the stored sections. With `page`, the
/// text starts at the first section of that page or slide or a later one. Sections of
/// different pages are separated by a blank line. Documents have no line numbers, so the
/// first line is always 1.
fn document_content(
    conn: &Connection,
    file: &FileEntry,
    page: Option<u32>,
) -> Result<PreviewContent, ApiError> {
    // A file kind this engine does not read (such as an old .doc) has no text at all.
    let read = TextFormat::of(file.kind, file.size, &file.name).is_some();
    let mut stmt = conn
        .prepare_cached(
            "SELECT page, text FROM sections WHERE file_id = ?1 ORDER BY coalesce(page, 0), ord",
        )
        .map_err(db_error)?;
    let mut rows = stmt.query([file.id]).map_err(db_error)?;
    let mut started = page.is_none();
    let mut text = String::new();
    let mut previous: Option<u32> = None;
    let mut any = false;
    while let Some(row) = rows.next().map_err(db_error)? {
        let number: Option<u32> = row.get(0).map_err(db_error)?;
        if !started {
            match (page, number) {
                (Some(wanted), Some(found)) if found >= wanted => started = true,
                _ => continue,
            }
        }
        if any && number != previous {
            // A blank line between pages, so that a page break is visible.
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push('\n');
        }
        let part: String = row.get(1).map_err(db_error)?;
        text.push_str(&part);
        any = true;
        previous = number;
        if text.len() > TEXT_BYTES {
            break;
        }
    }
    if !any {
        if !read {
            return Ok(none(NO_PREVIEW));
        }
        return unread_text(conn, file, none(NO_TEXT));
    }
    let mut truncated = false;
    if text.len() > TEXT_BYTES {
        let mut end = TEXT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        truncated = true;
    }
    Ok(PreviewContent::Text {
        text,
        first_line: 1,
        truncated,
    })
}

fn text_job_state(conn: &Connection, file_id: i64) -> Result<Option<String>, ApiError> {
    conn.query_row(
        "SELECT state FROM jobs WHERE file_id = ?1 AND kind IN ('text', 'pdf')",
        [file_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(db_error)
}

/// The text to show: the window starts at most `LINES_BEFORE` lines before `line`, or at
/// the beginning. It holds at most `TEXT_BYTES` bytes, cut on a character boundary, and
/// the line asked for always starts inside it. Lines are counted as the search counts
/// them, so a line found by `search` has the same number here.
fn text_window(full: &str, line: Option<u32>) -> (u32, String, bool) {
    let (first, start) = match line {
        None => (1, 0),
        Some(wanted) => {
            let wanted = wanted.max(1);
            let first_wanted = wanted.saturating_sub(LINES_BEFORE).max(1);
            let Some(target) = line_offset(full, wanted) else {
                // Past the end of the text: nothing to show.
                return (first_wanted, String::new(), false);
            };
            let mut first = first_wanted;
            while first < wanted {
                let Some(start) = line_offset(full, first) else {
                    break;
                };
                if target - start <= TEXT_BYTES {
                    break;
                }
                first += 1;
            }
            (first, line_offset(full, first).unwrap_or(target))
        }
    };
    let mut end = (start + TEXT_BYTES).min(full.len());
    while !full.is_char_boundary(end) {
        end -= 1;
    }
    (first, full[start..end].to_string(), end < full.len())
}

/// Byte offset where a 1-based line starts, or None if the text has fewer lines.
fn line_offset(text: &str, line: u32) -> Option<usize> {
    if line <= 1 {
        return Some(0);
    }
    text.match_indices('\n')
        .nth(line as usize - 2)
        .map(|(index, _)| index + 1)
}

/// The photo, decoded from disk at `max_px`. When it cannot be shown, the stored thumbnail
/// is used instead, at its stored size.
fn image_content(
    conn: &Connection,
    file: &FileEntry,
    max_px: u32,
    exists: bool,
) -> Result<PreviewContent, ApiError> {
    let fresh = if exists {
        decode_fresh(Path::new(&file.path), max_px)
    } else {
        Err(GONE)
    };
    match fresh {
        Ok((jpeg, width, height)) => Ok(image(&jpeg, width, height)),
        Err(reason) => match stored_thumbnail_with_size(conn, file)? {
            Some((jpeg, width, height)) => Ok(image(&jpeg, width, height)),
            None => Ok(none(reason)),
        },
    }
}

fn image(jpeg: &[u8], width: u32, height: u32) -> PreviewContent {
    PreviewContent::Image {
        jpeg: base64::engine::general_purpose::STANDARD.encode(jpeg),
        width,
        height,
    }
}

/// Decodes the photo, with its EXIF rotation, and makes a JPEG of it. The size is that of
/// the original. Returns the reason it could not be shown otherwise.
fn decode_fresh(path: &Path, max_px: u32) -> Result<(Vec<u8>, u32, u32), &'static str> {
    let _slot = DECODES.enter();
    let bytes = read_plain_file(path)?;
    let decoded = decode_photo_bytes(&bytes, path).map_err(|_| CANNOT_SHOW)?;
    drop(bytes);
    // Never enlarged: `make_thumbnail` only shrinks. The size is the original's.
    let jpeg = make_thumbnail(&decoded.image, max_px).map_err(|_| CANNOT_SHOW)?;
    Ok((jpeg, decoded.width, decoded.height))
}

/// Reads a regular file. A link that replaced the file after it was indexed is not
/// followed, and the read is cut off at the same size limit as indexing uses.
fn read_plain_file(path: &Path) -> Result<Vec<u8>, &'static str> {
    let before = fs::symlink_metadata(path).map_err(|_| GONE)?;
    if !before.is_file() {
        return Err(REPLACED);
    }
    // Opening a pipe that replaced the file would wait for a writer, so the open is checked.
    let file = match spotcast_platform::regular::open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => return Err(REPLACED),
        Err(_) => return Err(CANNOT_SHOW),
    };
    let opened = file.metadata().map_err(|_| CANNOT_SHOW)?;
    if !opened.is_file() || !same_file(&before, &opened) {
        return Err(REPLACED);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CANNOT_SHOW)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(CANNOT_SHOW);
    }
    Ok(bytes)
}

#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    // Links are told apart by the check above, and no other check is available here.
    true
}

fn stored_thumbnail(conn: &Connection, file: &FileEntry) -> Result<Option<Vec<u8>>, ApiError> {
    conn.query_row(
        "SELECT jpeg FROM thumbnails WHERE file_id = ?1",
        [file.id],
        |row| row.get(0),
    )
    .optional()
    .map_err(db_error)
}

fn stored_thumbnail_with_size(
    conn: &Connection,
    file: &FileEntry,
) -> Result<Option<(Vec<u8>, u32, u32)>, ApiError> {
    conn.query_row(
        "SELECT t.jpeg, i.width, i.height FROM thumbnails t \
           JOIN images i ON i.file_id = t.file_id WHERE t.file_id = ?1",
        [file.id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .map_err(db_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_starts_five_lines_before_the_line_asked_for() {
        let full: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let (first, text, truncated) = text_window(&full, Some(10));
        assert_eq!(first, 5);
        assert!(text.starts_with("line 5\n"));
        assert!(!truncated);
        // The first and the last line.
        assert_eq!(text_window(&full, Some(1)).0, 1);
        let (first, text, _) = text_window(&full, Some(20));
        assert_eq!(first, 15);
        assert!(text.ends_with("line 20\n"));
        // Asked for past the end: nothing.
        assert_eq!(text_window(&full, Some(99)).1, "");
    }

    #[test]
    fn no_line_means_the_beginning_and_a_long_text_is_cut_on_a_character() {
        let full = "é".repeat(10_000); // 20,000 bytes
        let (first, text, truncated) = text_window(&full, None);
        assert_eq!(first, 1);
        assert!(text.len() <= TEXT_BYTES);
        assert!(text.len() > TEXT_BYTES - 4);
        assert!(truncated);
    }

    #[test]
    fn the_line_asked_for_is_inside_the_window_even_after_long_lines() {
        // Five long lines before the target would not fit, so the window starts later.
        let long = format!("{}\n", "x".repeat(6 * 1024));
        let full = format!("{}target line\n", long.repeat(5));
        let (first, text, _) = text_window(&full, Some(6));
        assert!(first > 1 && first <= 6);
        assert!(text.contains("target line"));
        assert!(text.len() <= TEXT_BYTES);
    }

    #[test]
    fn no_more_than_two_decodes_run_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        static GATE: Gate = Gate::new();
        static INSIDE: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        let threads: Vec<_> = (0..6)
            .map(|_| {
                std::thread::spawn(|| {
                    let _slot = GATE.enter();
                    let now = INSIDE.fetch_add(1, Ordering::SeqCst) + 1;
                    MOST.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    INSIDE.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(MOST.load(Ordering::SeqCst), MAX_DECODES);
    }

    #[test]
    fn line_numbers_are_counted_from_one() {
        assert_eq!(line_offset("a\nbc\n", 1), Some(0));
        assert_eq!(line_offset("a\nbc\n", 2), Some(2));
        assert_eq!(line_offset("a\nbc\n", 3), Some(5));
        assert_eq!(line_offset("a\nbc\n", 4), None);
    }
}
