//! The user's settings: reading them, changing them, and making a change take effect.
//!
//! A change is checked as a whole and saved in one transaction. Then the queue and the
//! scanner are told. A change of the excluded folders scans every chosen folder at once,
//! so the entries of a newly excluded folder go and those of a folder brought back come.

use std::path::{Path, PathBuf};

use spotcast_core::folders;
use spotcast_core::jobs::JobKind;
use spotcast_core::scan::ScanOptions;
use spotcast_core::usage;
use spotcast_core::user_settings::{Change, UserSettings};
use spotcast_proto::{ReplyBody, SettingsInfo};

use crate::requests::ApiError;
use crate::shared::{Shared, lock};

pub(crate) fn info(settings: &UserSettings) -> SettingsInfo {
    SettingsInfo {
        contents: settings.contents,
        photos: settings.photos,
        battery: settings.battery.as_str().to_string(),
        excluded: settings.excluded.clone(),
        max_index_mb: settings.max_index_mb,
    }
}

/// The index limit in bytes, for the queue. None for no limit.
pub(crate) fn index_limit_bytes(settings: &UserSettings) -> Option<u64> {
    settings.max_index_mb.map(spotcast_core::bytes_for_mb)
}

/// The kinds of work that the settings switch off.
pub(crate) fn disabled_kinds(settings: &UserSettings) -> Vec<JobKind> {
    let mut kinds = Vec::new();
    if !settings.contents {
        // Scanned pages are the text of a document, so only the contents setting covers them.
        kinds.extend([
            JobKind::Text,
            JobKind::Pdf,
            JobKind::Embed,
            JobKind::ScannedPdf,
        ]);
    }
    if !settings.photos {
        kinds.push(JobKind::Image);
    }
    // Text in pictures needs both: it is a picture's text, and it is OCR work.
    if !settings.photos || !settings.contents {
        kinds.push(JobKind::ImageText);
    }
    kinds
}

pub(crate) fn excluded_paths(settings: &UserSettings) -> Vec<PathBuf> {
    settings.excluded.iter().map(PathBuf::from).collect()
}

pub(crate) fn read(shared: &Shared) -> Result<ReplyBody, ApiError> {
    Ok(ReplyBody::Settings {
        settings: info(&lock(&shared.settings)),
    })
}

pub(crate) fn change(shared: &Shared, change: Change) -> Result<ReplyBody, ApiError> {
    let (next, excluded_changed) = {
        let mut current = lock(&shared.settings);
        let chosen: Vec<String> = folders::list(&shared.db.reader()?)?
            .into_iter()
            .map(|f| f.path)
            .collect();
        let next = current.with_change(&change, &chosen)?;
        shared.db.write(|tx| next.save(tx))?;
        shared.queue.set_gates(disabled_kinds(&next), next.battery);
        shared.queue.set_index_limit(index_limit_bytes(&next))?;
        let excluded_changed = current.excluded != next.excluded;
        if excluded_changed {
            shared.scanner.set_excluded(excluded_paths(&next));
        }
        *current = next.clone();
        (next, excluded_changed)
    };
    // The scan runs without the settings lock, so status and other reads are not held up.
    if excluded_changed {
        resync(shared)?;
    }
    Ok(ReplyBody::Settings {
        settings: info(&next),
    })
}

/// Scans every chosen folder now, then forgets the usage of files that are gone, as a
/// removed folder does. Then the watches are placed again.
fn resync(shared: &Shared) -> Result<(), ApiError> {
    for folder in folders::list(&shared.db.reader()?)? {
        let report =
            shared
                .scanner
                .scan_folder(&folder, &ScanOptions::default(), &shared.stopping)?;
        (shared.on_scan)(&report);
    }
    let forgotten = shared.db.write(|tx| usage::forget_missing_files(tx))?;
    shared.usages.forget_files(&forgotten);
    shared.rescan();
    Ok(())
}

/// Drops the exclusions inside a folder that is being removed, so they do not apply
/// again if the folder is chosen later.
pub(crate) fn forget_under(shared: &Shared, folder: &str) -> Result<(), ApiError> {
    let mut current = lock(&shared.settings);
    let folder = Path::new(folder);
    let kept: Vec<String> = current
        .excluded
        .iter()
        .filter(|e| !Path::new(e).starts_with(folder))
        .cloned()
        .collect();
    if kept.len() == current.excluded.len() {
        return Ok(());
    }
    let next = UserSettings {
        excluded: kept,
        ..current.clone()
    };
    shared.db.write(|tx| next.save(tx))?;
    shared.scanner.set_excluded(excluded_paths(&next));
    *current = next;
    Ok(())
}
