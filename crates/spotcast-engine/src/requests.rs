//! Requests that are answered at once. Searches are handled in `conn`.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use spotcast_core::folders::{self, Folder, FolderState};
use spotcast_core::image_text as core_image_text;
use spotcast_core::scan::{ScanOptions, ScanOutcome};
use spotcast_core::usage::{self, Kind};
use spotcast_core::{ChangeSink, Database, Error, FileChange};
use spotcast_proto::{
    Body, FailureInfo, FolderInfo, ImageTextStatus, IndexStatus, MAX_FAILURES_LIMIT,
    MAX_SEARCH_LIMIT, MeaningStatus, PROTOCOL, PdfStatus, PhotoStatus, ReplyBody, StatusInfo,
    error_code,
};

use crate::photos::MODEL_KEY;
use crate::preview;
use crate::progress;
use crate::ranking::Usages;
use crate::resolve;
use crate::search::{now_seconds, photo_item};
use crate::settings_api;
use crate::shared::Shared;
use crate::similar;

#[derive(Debug)]
pub(crate) struct ApiError {
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        match e {
            Error::FolderOverlap { .. } => ApiError::new(error_code::FOLDER_OVERLAP, e.to_string()),
            Error::NotFound(_) => ApiError::new(error_code::NOT_FOUND, e.to_string()),
            Error::Invalid(message) => ApiError::new(error_code::INVALID, message),
            _ => {
                eprintln!("spotcastd: a request failed");
                ApiError::new(
                    error_code::INTERNAL,
                    "the engine could not finish the request",
                )
            }
        }
    }
}

type Reply = Result<ReplyBody, ApiError>;

/// Makes the next request panic. For tests only, never reachable from a message.
#[cfg(test)]
pub(crate) static PANIC_NEXT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Answers every request except a search.
pub(crate) fn handle(shared: &Shared, body: Body) -> Reply {
    #[cfg(test)]
    if PANIC_NEXT.swap(false, Ordering::SeqCst) {
        panic!("a panic made by a test");
    }
    match body {
        Body::Hello { .. } => Ok(ReplyBody::Hello {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").to_string(),
        }),
        Body::Similar { path, limit } => similar(shared, &path, limit),
        Body::Resolve { file_id, path } => resolve::resolve(&shared.db, file_id, &path),
        Body::Thumbnail { file_id, path } => preview::thumbnail(shared, file_id, &path),
        Body::Preview {
            file_id,
            path,
            line,
            page,
            max_px,
        } => preview::preview(shared, file_id, &path, line, page, max_px),
        Body::Status => status(shared),
        Body::Folders => Ok(ReplyBody::Folders {
            folders: folders::list(&shared.db.reader()?)?
                .iter()
                .map(folder_info)
                .collect(),
        }),
        Body::AddFolder { path } => add_folder(shared, &path),
        Body::RemoveFolder { path } => remove_folder(shared, &path),
        Body::SetFolder { path, read_images } => set_folder(shared, &path, read_images),
        Body::Settings => settings_api::read(shared),
        Body::ChangeSettings {
            contents,
            photos,
            battery,
            excluded,
            max_index_mb,
        } => settings_api::change(
            shared,
            spotcast_core::user_settings::Change {
                contents,
                photos,
                battery,
                excluded,
                max_index_mb,
            },
        ),
        Body::Rescan { accept_empty } => rescan(shared, accept_empty.as_deref()),
        Body::Pause => {
            shared.queue.pause()?;
            Ok(done())
        }
        Body::Resume => {
            shared.queue.resume()?;
            Ok(done())
        }
        Body::RetryFailed => Ok(ReplyBody::Done {
            count: Some(shared.queue.retry_failed()?),
        }),
        Body::Failures { limit } => failures(shared, limit),
        Body::CheckModels => {
            shared.queue.wake();
            Ok(done())
        }
        Body::WarmUp => {
            shared.query_model.warm_up();
            shared.meaning_model.warm_up();
            shared.apps.reload_in_background();
            Ok(done())
        }
        Body::Used { kind, key } => used(shared, &kind, &key),
        // The connection sends the reply, then asks the engine to stop.
        Body::Shutdown => Ok(done()),
        // Handled by the connection, which owns the searches.
        Body::Search { .. } => Err(ApiError::new(error_code::INTERNAL, "not a plain request")),
    }
}

fn done() -> ReplyBody {
    ReplyBody::Done { count: None }
}

fn folder_info(folder: &Folder) -> FolderInfo {
    FolderInfo {
        id: folder.id,
        path: folder.path.clone(),
        state: folder.state.as_str().to_string(),
        added_at: folder.added_at,
        read_images: folder.read_images,
    }
}

fn absolute(path: &str) -> Result<&Path, ApiError> {
    let path = Path::new(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(ApiError::new(
            error_code::INVALID,
            "the folder path must be absolute",
        ))
    }
}

fn add_folder(shared: &Shared, path: &str) -> Reply {
    let path = absolute(path)?;
    let folder = shared.db.write(|tx| folders::add(tx, path))?;
    shared.folders_changed();
    Ok(ReplyBody::Folder {
        folder: folder_info(&folder),
    })
}

/// Finds a chosen folder by path. Separators are compared by components, so a path with
/// a trailing slash or mixed separators still matches.
fn find_folder(shared: &Shared, path: &str) -> Result<Folder, ApiError> {
    let path = absolute(path)?;
    let list = folders::list(&shared.db.reader()?)?;
    let rebuilt = |p: &Path| p.components().collect::<PathBuf>();
    let same = |wanted: &Path| {
        let wanted = rebuilt(wanted);
        list.iter().find(|f| rebuilt(Path::new(&f.path)) == wanted)
    };
    if let Some(found) = same(path) {
        return Ok(found.clone());
    }
    // The folder may be reached through a link.
    if let Ok(real) = path.canonicalize()
        && let Some(found) = same(&real)
    {
        return Ok(found.clone());
    }
    Err(ApiError::new(
        error_code::NOT_FOUND,
        "that folder has not been added",
    ))
}

/// Switches text in the pictures of a chosen folder on or off. Replies with the folder.
fn set_folder(shared: &Shared, path: &str, read_images: bool) -> Reply {
    let folder = find_folder(shared, path)?;
    let key = shared.text_reader.key().to_string();
    shared
        .db
        .write(|tx| core_image_text::set_folder(tx, folder.id, read_images, &key))?;
    shared.queue.wake();
    let folder = find_folder(shared, &folder.path)?;
    Ok(ReplyBody::Folder {
        folder: folder_info(&folder),
    })
}

fn remove_folder(shared: &Shared, path: &str) -> Reply {
    let folder = find_folder(shared, path)?;
    remove_folder_row(&shared.db, shared.sink.as_ref(), &shared.usages, folder.id)?;
    settings_api::forget_under(shared, &folder.path)?;
    shared.folders_changed();
    Ok(done())
}

/// Removes the folder and tells the in-memory copies in the same locked step, so a scan that
/// is still running cannot add entries between the two.
///
/// The usage of the files that are gone is deleted too, so that a folder added again does
/// not rank its files by what the user opened before.
fn remove_folder_row(
    db: &Database,
    sink: &dyn ChangeSink,
    usages: &Usages,
    id: i64,
) -> Result<(), Error> {
    db.write_then(
        |tx| {
            let file_ids = folders::remove(tx, id)?;
            let forgotten = usage::forget_missing_files(tx)?;
            Ok((file_ids, forgotten))
        },
        |(file_ids, forgotten)| {
            let changes: Vec<FileChange> =
                file_ids.iter().map(|&id| FileChange::Removed(id)).collect();
            sink.apply(&changes);
            usages.forget_files(forgotten);
        },
    )?;
    Ok(())
}

fn rescan(shared: &Shared, accept_empty: Option<&str>) -> Reply {
    if let Some(path) = accept_empty {
        let folder = find_folder(shared, path)?;
        // The scanner takes one scan at a time, so this waits for a running one.
        // No lock of ours is held meanwhile.
        let options = ScanOptions {
            accept_empty: true,
            ..ScanOptions::default()
        };
        let report = shared
            .scanner
            .scan_folder(&folder, &options, &shared.stopping)?;
        (shared.on_scan)(&report);
        if report.outcome == ScanOutcome::Unavailable {
            return Err(ApiError::new(
                error_code::UNAVAILABLE,
                "that folder cannot be read right now",
            ));
        }
    }
    shared.rescan();
    Ok(done())
}

fn similar(shared: &Shared, path: &str, limit: u32) -> Reply {
    if !(1..=MAX_SEARCH_LIMIT).contains(&limit) {
        return Err(ApiError::new(
            error_code::INVALID,
            format!("the limit must be from 1 to {MAX_SEARCH_LIMIT}"),
        ));
    }
    if !Path::new(path).is_absolute() {
        return Err(ApiError::new(
            error_code::INVALID,
            "the photo path must be absolute",
        ));
    }
    let hits = similar::find(&shared.db, &shared.photo_index, path, limit as usize)?;
    Ok(ReplyBody::Results {
        complete: true,
        items: Vec::new(),
        photos: hits.iter().map(photo_item).collect(),
        apps: Vec::new(),
    })
}

/// Records that the user opened an app or a file. The key must be a known app id, or a
/// path that is in the index.
fn used(shared: &Shared, kind: &str, key: &str) -> Reply {
    let Some(kind) = Kind::parse(kind) else {
        return Err(ApiError::new(
            error_code::INVALID,
            "the kind must be app or file",
        ));
    };
    let known = match kind {
        Kind::App => shared.apps.snapshot().contains(key),
        Kind::File => indexed(&shared.db.reader()?, key)?,
    };
    if !known {
        return Err(ApiError::new(
            error_code::NOT_FOUND,
            "that app or file is not known",
        ));
    }
    shared.usages.record(&shared.db, kind, key, now_seconds())?;
    Ok(done())
}

/// True if a file or folder with this path is in the index.
fn indexed(conn: &rusqlite::Connection, path: &str) -> spotcast_core::Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM files WHERE path = ?1",
        [path],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn failures(shared: &Shared, limit: u32) -> Reply {
    if !(1..=MAX_FAILURES_LIMIT).contains(&limit) {
        return Err(ApiError::new(
            error_code::INVALID,
            format!("the limit must be from 1 to {MAX_FAILURES_LIMIT}"),
        ));
    }
    let failed = shared.queue.failures(limit as usize)?;
    Ok(ReplyBody::Failures {
        failures: failed
            .into_iter()
            .map(|f| FailureInfo {
                file_id: f.file_id,
                path: f.path,
                job: f.kind.as_str().to_string(),
                attempts: f.attempts,
                error: f.error,
            })
            .collect(),
    })
}

fn status(shared: &Shared) -> Reply {
    let conn = shared.db.reader()?;
    let files: i64 = conn
        .query_row(
            "SELECT count(*) FROM files WHERE kind != 'folder'",
            [],
            |row| row.get(0),
        )
        .map_err(Error::from)?;
    let chosen = folders::list(&conn)?;
    let queue = shared.queue.status()?;
    let watch = shared.watch_status();
    // A folder that has not had its first scan yet is about to be scanned.
    let first_scan_pending =
        shared.has_watcher() && chosen.iter().any(|f| f.state == FolderState::New);
    let mut problems = folder_problems(&chosen);
    problems.extend(watch.problem);
    if spotcast_core::check::damage_seen() {
        problems.push(DAMAGED_PROBLEM.to_string());
    } else if shared.folders_lost {
        problems.push(FOLDERS_LOST_PROBLEM.to_string());
    } else if shared.index_rebuilt {
        problems.push(REBUILT_PROBLEM.to_string());
    }
    if queue.disk_full {
        problems.push(DISK_FULL_PROBLEM.to_string());
    }
    let photos = PhotoStatus {
        indexed: spotcast_core::photos::count(&conn, MODEL_KEY)?,
        // Photos switched off are not work that is left.
        waiting: if progress::photos_on(shared) {
            queue.waiting_images
        } else {
            0
        },
        model: if shared.photo_models.installed() {
            "ready"
        } else {
            "missing"
        }
        .to_string(),
    };
    let pdf = PdfStatus {
        // PDF work switched off with the contents is not work that is left.
        waiting: if crate::shared::lock(&shared.settings).contents {
            pdf_waiting(&conn)?
        } else {
            0
        },
        library: if shared.pdf_library.installed().is_some() {
            "ready"
        } else {
            "missing"
        }
        .to_string(),
    };
    let contents = crate::shared::lock(&shared.settings).contents;
    let image_text = image_text_status(shared, &chosen, &queue)?;
    let meaning = MeaningStatus {
        // Meaning work switched off with the contents is not work that is left.
        waiting: if contents { queue.waiting_meaning } else { 0 },
        failed: if contents { queue.failed_meaning } else { 0 },
        model: if shared.passage_models.installed() {
            "ready"
        } else {
            "missing"
        }
        .to_string(),
    };
    if queue.failed > 0 {
        problems.push(failed_problem(queue.failed));
    }
    if queue.index.full {
        problems.push(index_full_problem(queue.index.limit));
    }
    // A missing reader is a problem only while a kind that needs it is switched on and has work:
    // pictures need photos and contents, scanned pages need the contents.
    let scans_wait = contents_on(shared) && queue.waiting_scanned_pdf > 0;
    if image_text.folders > 0
        && image_text.model == "missing"
        && (picture_text_on(shared) || scans_wait)
    {
        problems.push(IMAGE_TEXT_PROBLEM.to_string());
    }
    if shared.photo_search_failed.load(Ordering::Relaxed) {
        problems.push(PHOTO_SEARCH_PROBLEM.to_string());
    } else if photos.indexed > 0 && !shared.query_model.installed() {
        problems.push(NO_TEXT_MODEL_PROBLEM.to_string());
    }
    if shared.meaning_search_failed.load(Ordering::Relaxed) {
        problems.push(MEANING_SEARCH_PROBLEM.to_string());
    }
    Ok(ReplyBody::Status(StatusInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        files: u64::try_from(files).unwrap_or(0),
        folders: chosen.len() as u64,
        waiting: queue.waiting,
        retrying: queue.retrying,
        running: queue.running,
        failed: queue.failed,
        paused: queue.paused,
        on_battery: queue.on_battery,
        scanning: watch.scanning || first_scan_pending,
        watched: watch.watched,
        unwatched: watch.unwatched,
        photos,
        pdf,
        meaning,
        image_text,
        problems,
        progress: progress::progress(shared)?,
        index: IndexStatus {
            bytes: queue.index.bytes,
            limit: queue.index.limit,
            full: queue.index.full,
        },
    }))
}

const DAMAGED_PROBLEM: &str = "The index is damaged. Restart Spotcast to rebuild it.";
const REBUILT_PROBLEM: &str = "The index was damaged and is being rebuilt.";
const FOLDERS_LOST_PROBLEM: &str = "The index was damaged and not all of your folders could be \
     read from it. Run `spotcast folders list` and add any that are missing. The damaged file \
     is kept as spotcast-damaged.db in the data folder until the next start.";
const DISK_FULL_PROBLEM: &str = "The disk is full, so indexing is waiting. Free some space.";

/// The problem shown while the index is held at its limit. Names are still found.
fn index_full_problem(limit: Option<u64>) -> String {
    let mb = limit.map_or(0, |bytes| bytes / spotcast_core::MEGABYTE);
    format!(
        "The index has reached its limit of {} MB, so new files are found by name only. \
         Raise the limit in the settings, or remove a folder.",
        group_thousands(mb)
    )
}

/// Digits in groups of three, as in "2,000".
fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

const IMAGE_TEXT_PROBLEM: &str = "Text in pictures and scans is switched on for a folder, but its \
     reader is not installed, so the pictures and scans are not read yet. Run \
     `spotcast ocr setup` to install it.";

/// True while text in pictures is switched on: it needs both photos and contents.
fn picture_text_on(shared: &Shared) -> bool {
    let settings = crate::shared::lock(&shared.settings);
    settings.photos && settings.contents
}

/// True while the contents are read, which is what scanned pages of PDFs need.
fn contents_on(shared: &Shared) -> bool {
    crate::shared::lock(&shared.settings).contents
}

/// The state of text in pictures: how many folders have it on, the jobs waiting for it and
/// whether its reader is installed.
fn image_text_status(
    shared: &Shared,
    chosen: &[Folder],
    queue: &spotcast_core::QueueStatus,
) -> Result<ImageTextStatus, ApiError> {
    Ok(ImageTextStatus {
        // Pictures are switched off with the photos or the contents, and scans with the
        // contents only. Work that is switched off is not work that is left.
        waiting: (if picture_text_on(shared) {
            queue.waiting_image_text
        } else {
            0
        }) + (if contents_on(shared) {
            queue.waiting_scanned_pdf
        } else {
            0
        }),
        folders: chosen.iter().filter(|f| f.read_images).count() as u64,
        model: if shared.text_reader.installed() {
            "ready"
        } else {
            "missing"
        }
        .to_string(),
    })
}

const PHOTO_SEARCH_PROBLEM: &str = "Photo search is not working: its text model could not be \
     loaded or run. Names and contents are still searched. Run `spotcast photos setup` to \
     download the model again.";

const MEANING_SEARCH_PROBLEM: &str = "Search by meaning is not working: its text model could not \
     be loaded or run. Names and contents are still searched. Run `spotcast documents setup` to \
     download the model again.";

const NO_TEXT_MODEL_PROBLEM: &str = "Photo search is off, because its text model is not \
     downloaded. Run `spotcast photos setup`.";

/// PDF jobs that are queued, including those waiting for the library.
fn pdf_waiting(conn: &rusqlite::Connection) -> Result<u64, ApiError> {
    let count: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE kind = 'pdf' AND state = 'queued'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| ApiError::from(spotcast_core::Error::from(e)))?;
    Ok(u64::try_from(count).unwrap_or(0))
}

fn failed_problem(failed: u64) -> String {
    let what = if failed == 1 {
        "1 file could not be read".to_string()
    } else {
        format!("{failed} files could not be read")
    };
    format!("{what}. Run `spotcast failures` to see them.")
}

/// Quotes text for a Unix shell, so the command in a message can be pasted.
fn shell_quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn folder_problems(chosen: &[Folder]) -> Vec<String> {
    chosen
        .iter()
        .filter_map(|f| match f.state {
            FolderState::Unavailable => Some(format!(
                "The folder {} cannot be read right now. Its files are kept until it comes back.",
                f.path
            )),
            FolderState::Emptied => Some(format!(
                "The folder {} now reads as empty, so its files are kept. If it was emptied \
                 on purpose, run `spotcast rescan --accept-empty {}`.",
                f.path,
                shell_quote(&f.path)
            )),
            FolderState::New | FolderState::Ready => None,
        })
        .collect()
}

impl Shared {
    pub(crate) fn has_watcher(&self) -> bool {
        crate::shared::lock(&self.watcher).is_some()
    }

    /// Whether the engine has been asked to stop.
    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use spotcast_core::names::NameIndex;
    use spotcast_core::scan::{ScanOutcome, Scanner};

    /// Removes the folder, the way `remove_folder_row` does, right after the first batch
    /// is committed. A second connection is used, because the sink runs while the
    /// writer's lock is held.
    struct RemoveAfterFirstBatch {
        db_path: std::path::PathBuf,
        names: Arc<NameIndex>,
        folder_id: i64,
        done: Mutex<bool>,
    }

    impl ChangeSink for RemoveAfterFirstBatch {
        fn apply(&self, changes: &[FileChange]) {
            self.names.apply(changes);
            let mut done = self.done.lock().unwrap();
            if !*done {
                *done = true;
                let conn = rusqlite::Connection::open(&self.db_path).unwrap();
                conn.pragma_update(None, "foreign_keys", "ON").unwrap();
                let ids: Vec<i64> = {
                    let mut stmt = conn
                        .prepare("SELECT id FROM files WHERE folder_id = ?1")
                        .unwrap();
                    stmt.query_map([self.folder_id], |r| r.get(0))
                        .unwrap()
                        .map(Result::unwrap)
                        .collect()
                };
                conn.execute("DELETE FROM folders WHERE id = ?1", [self.folder_id])
                    .unwrap();
                let removed: Vec<FileChange> = ids.into_iter().map(FileChange::Removed).collect();
                self.names.apply(&removed);
            }
        }
    }

    #[test]
    fn the_failed_files_sentence_has_a_singular() {
        assert!(failed_problem(1).starts_with("1 file could not be read."));
        assert!(failed_problem(2).starts_with("2 files could not be read."));
    }

    #[test]
    fn paths_are_quoted_for_the_shell() {
        assert_eq!(shell_quote("/home/u/docs"), "/home/u/docs");
        assert_eq!(shell_quote("/home/u/my docs"), "'/home/u/my docs'");
        assert_eq!(shell_quote("/a$HOME/b"), "'/a$HOME/b'");
        assert_eq!(shell_quote("/it's"), "'/it'\\''s'");
        assert_eq!(shell_quote("/a\"b"), "'/a\"b'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn a_scan_still_running_cannot_bring_back_a_removed_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir_all(&root).unwrap();
        // More than one batch of 500.
        for i in 0..1300 {
            fs::write(root.join(format!("file-{i}.txt")), "x").unwrap();
        }
        let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
        let names = Arc::new(NameIndex::new());
        let folder = db.write(|tx| folders::add(tx, &root)).unwrap();
        let sink = Arc::new(RemoveAfterFirstBatch {
            db_path: db.path().to_path_buf(),
            names: names.clone(),
            folder_id: folder.id,
            done: Mutex::new(false),
        });
        let scanner = Scanner::new(db.clone(), sink);
        let report = scanner
            .scan_folder(&folder, &ScanOptions::default(), &AtomicBool::new(false))
            .unwrap();
        assert_eq!(report.outcome, ScanOutcome::Cancelled);
        assert_eq!(names.len(), 0);
        let count: i64 = db
            .reader()
            .unwrap()
            .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
}
