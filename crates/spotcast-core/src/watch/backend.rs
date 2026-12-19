//! The part of watching that talks to the operating system, behind a small trait so
//! that tests can use a fake.

use std::io::ErrorKind as IoKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::event::{AccessKind, AccessMode, ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::error::{Error, Result};

/// What a backend reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// Something at this path was created or changed.
    Changed(PathBuf),
    /// This path was removed or renamed away. Watches at or below it are dead.
    Gone(PathBuf),
    /// The system dropped events, so anything may have changed.
    Overflow,
}

/// Why a watch could not be placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchFailure {
    /// The system's limit on watches was reached.
    LimitReached,
    /// The folder is gone.
    Missing,
    Other(String),
}

/// Where a backend sends its events. It may be called from any thread.
pub type EventSink = Arc<dyn Fn(WatchEvent) + Send + Sync>;

pub trait WatchBackend: Send {
    /// True if each folder needs its own watch. False if one watch covers a whole
    /// chosen folder.
    fn per_folder(&self) -> bool;
    fn watch(&mut self, path: &Path) -> std::result::Result<(), WatchFailure>;
    /// Stops watching. A path that is not watched is ignored.
    fn unwatch(&mut self, path: &Path);
}

/// Makes a backend that reports to the sink.
pub type BackendFactory = Box<dyn FnOnce(EventSink) -> Result<Box<dyn WatchBackend>> + Send>;

struct NotifyBackend {
    watcher: RecommendedWatcher,
    per_folder: bool,
}

/// The operating system's own watcher. Linux watches each folder on its own, and
/// other systems watch a whole chosen folder at once.
pub fn system_backend(sink: EventSink) -> Result<Box<dyn WatchBackend>> {
    let handler = move |result: notify::Result<Event>| match result {
        Ok(event) => map_event(&event).into_iter().for_each(|e| sink(e)),
        // An error from the watcher may mean events were lost.
        Err(_) => sink(WatchEvent::Overflow),
    };
    let watcher = notify::recommended_watcher(handler)
        .map_err(|e| Error::invalid(format!("could not start watching: {e}")))?;
    Ok(Box::new(NotifyBackend {
        watcher,
        per_folder: cfg!(target_os = "linux"),
    }))
}

impl WatchBackend for NotifyBackend {
    fn per_folder(&self) -> bool {
        self.per_folder
    }

    fn watch(&mut self, path: &Path) -> std::result::Result<(), WatchFailure> {
        let mode = if self.per_folder {
            RecursiveMode::NonRecursive
        } else {
            RecursiveMode::Recursive
        };
        self.watcher.watch(path, mode).map_err(failure)
    }

    fn unwatch(&mut self, path: &Path) {
        // A watch that the system already dropped, such as one on a deleted folder,
        // reports an error that does not matter.
        let _ = self.watcher.unwatch(path);
    }
}

fn failure(err: notify::Error) -> WatchFailure {
    match err.kind {
        notify::ErrorKind::MaxFilesWatch => WatchFailure::LimitReached,
        notify::ErrorKind::PathNotFound => WatchFailure::Missing,
        notify::ErrorKind::Io(ref io) if io.kind() == IoKind::NotFound => WatchFailure::Missing,
        _ => WatchFailure::Other(err.to_string()),
    }
}

/// Turns the library's event into ours. Reading a file is not a change, so access
/// events are dropped, except the close of a file that was open for writing.
pub(crate) fn map_event(event: &Event) -> Vec<WatchEvent> {
    let changed = |paths: &[PathBuf]| paths.iter().cloned().map(WatchEvent::Changed).collect();
    let gone = |paths: &[PathBuf]| paths.iter().cloned().map(WatchEvent::Gone).collect();
    let mut mapped: Vec<WatchEvent> = match &event.kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => changed(&event.paths),
        EventKind::Access(_) => Vec::new(),
        EventKind::Remove(_) => gone(&event.paths),
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => changed(&event.paths),
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => match event.paths.split_first() {
            Some((from, to)) => std::iter::once(WatchEvent::Gone(from.clone()))
                .chain(to.iter().cloned().map(WatchEvent::Changed))
                .collect(),
            None => Vec::new(),
        },
        EventKind::Modify(ModifyKind::Name(_)) => gone(&event.paths),
        _ => changed(&event.paths),
    };
    if event.need_rescan() {
        mapped.push(WatchEvent::Overflow);
    }
    mapped
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, RemoveKind};

    fn event(kind: EventKind, paths: &[&str]) -> Event {
        let mut event = Event::new(kind);
        for path in paths {
            event = event.add_path(PathBuf::from(path));
        }
        event
    }

    #[test]
    fn reading_a_file_is_not_a_change() {
        for mode in [AccessMode::Any, AccessMode::Read, AccessMode::Execute] {
            let open = event(EventKind::Access(AccessKind::Open(mode)), &["/r/a"]);
            assert!(map_event(&open).is_empty());
            let close = event(EventKind::Access(AccessKind::Close(mode)), &["/r/a"]);
            assert!(map_event(&close).is_empty(), "{mode:?}");
        }
        assert!(map_event(&event(EventKind::Access(AccessKind::Read), &["/r/a"])).is_empty());
    }

    #[test]
    fn closing_after_writing_is_a_change() {
        let close = event(
            EventKind::Access(AccessKind::Close(AccessMode::Write)),
            &["/r/a"],
        );
        assert_eq!(map_event(&close), vec![WatchEvent::Changed("/r/a".into())]);
    }

    #[test]
    fn creates_and_writes_are_changes_and_removes_are_gone() {
        let create = event(EventKind::Create(CreateKind::Folder), &["/r/d"]);
        assert_eq!(map_event(&create), vec![WatchEvent::Changed("/r/d".into())]);
        let write = event(
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            &["/r/a"],
        );
        assert_eq!(map_event(&write), vec![WatchEvent::Changed("/r/a".into())]);
        let remove = event(EventKind::Remove(RemoveKind::Folder), &["/r/d"]);
        assert_eq!(map_event(&remove), vec![WatchEvent::Gone("/r/d".into())]);
    }

    #[test]
    fn a_rename_forgets_the_old_path_and_reports_the_new_one() {
        let from = event(
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            &["/r/x"],
        );
        assert_eq!(map_event(&from), vec![WatchEvent::Gone("/r/x".into())]);
        let to = event(
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            &["/r/y"],
        );
        assert_eq!(map_event(&to), vec![WatchEvent::Changed("/r/y".into())]);
        let both = event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &["/r/x", "/r/y"],
        );
        assert_eq!(
            map_event(&both),
            vec![
                WatchEvent::Gone("/r/x".into()),
                WatchEvent::Changed("/r/y".into())
            ]
        );
    }

    #[test]
    fn a_rescan_flag_means_events_were_dropped() {
        let flagged = event(EventKind::Other, &[]).set_flag(notify::event::Flag::Rescan);
        assert_eq!(map_event(&flagged), vec![WatchEvent::Overflow]);
    }

    #[test]
    fn the_watch_limit_is_told_apart() {
        let limit = notify::Error::new(notify::ErrorKind::MaxFilesWatch);
        assert_eq!(failure(limit), WatchFailure::LimitReached);
        let missing = notify::Error::new(notify::ErrorKind::PathNotFound);
        assert_eq!(failure(missing), WatchFailure::Missing);
    }
}
