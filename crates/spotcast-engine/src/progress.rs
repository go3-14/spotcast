//! The progress of text and photo work, for `status`.

use spotcast_core::jobs::JobKind;
use spotcast_core::{Error, Progress};
use spotcast_proto::{KindProgress, ProgressInfo};

use crate::shared::{Shared, lock};

/// Progress of both kinds. Photos start after the text, so the photo estimate adds the
/// text time left when it is known, and is unknown otherwise.
pub(crate) fn progress(shared: &Shared) -> Result<ProgressInfo, Error> {
    let text = shared.queue.progress(JobKind::Text)?;
    let photos = shared.queue.progress(JobKind::Image)?;
    let photos_seconds = match (photos.seconds_left, text.left) {
        (Some(p), 0) => Some(p),
        (Some(p), _) => text.seconds_left.map(|t| t + p),
        (None, _) => None,
    };
    Ok(ProgressInfo {
        text: kind(text, text.seconds_left),
        photos: kind(photos, photos_seconds),
    })
}

/// Whether photo work is switched on, for the count of photos waiting.
pub(crate) fn photos_on(shared: &Shared) -> bool {
    lock(&shared.settings).photos
}

fn kind(progress: Progress, seconds_left: Option<u64>) -> KindProgress {
    KindProgress {
        done: progress.done,
        left: progress.left,
        seconds_left,
    }
}
