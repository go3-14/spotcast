//! The progress of text and photo work, for `status`.

use spotcast_core::jobs::JobKind;
use spotcast_core::{Error, Progress};
use spotcast_proto::{KindProgress, ProgressInfo};

use crate::shared::{Shared, lock};

/// Progress of both kinds. Photos start after the text, so the photo estimate adds the
/// text time left when it is known, and is unknown otherwise.
pub(crate) fn progress(shared: &Shared) -> Result<ProgressInfo, Error> {
    let text = both(
        shared.queue.progress(JobKind::Text)?,
        shared.queue.progress(JobKind::Pdf)?,
    );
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

/// Text files and PDFs as one. The time left is known only if it is known for each of the
/// two that has work left.
fn both(text: Progress, pdf: Progress) -> Progress {
    let seconds = |p: Progress| if p.left == 0 { Some(0) } else { p.seconds_left };
    let left = text.left + pdf.left;
    Progress {
        done: text.done + pdf.done,
        left,
        seconds_left: seconds(text)
            .zip(seconds(pdf))
            .map(|(a, b)| a + b)
            .filter(|_| left > 0),
    }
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
