//! Renders one page of a PDF to pixels, for OCR. Like reading text, the drawing runs in a
//! child program, `spotcastd --render-pdf-page LIBRARY`, so a crash or a hang costs one page.
//! The parent checks the size the child reports before it allocates anything, and never
//! takes more than `MAX_BYTES`. See "Scanned pages" in `docs/ENGINE.md`.

use std::ffi::OsStr;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use spotcast_core::queue::Stopping;
use spotcast_models::RgbImage;

use super::process::{GaveUp, kill, read_line_capped, receive, spawn, wait_until};
use super::protocol::{ERR_LIBRARY, RENDER_FLAG, RenderHeader};

/// Longest side of a rendered page, in pixels.
pub const MAX_SIDE: u32 = 2400;
/// A page is never drawn at a higher resolution than this, in dots per inch.
pub const MAX_DPI: f32 = 200.0;
/// The most pixel bytes a child may send: the largest page, as RGB.
pub const MAX_BYTES: usize = MAX_SIDE as usize * MAX_SIDE as usize * 3;
/// Longest the child may take for one page, from start to exit.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// The longest header line the child may send.
const MAX_HEADER_BYTES: usize = 4096;

const START_FAILED: &str = "the PDF page could not be drawn: the reader could not be started";
const LIBRARY_FAILED: &str = "the PDF library could not be loaded";

/// Why a page could not be rendered.
#[derive(Debug, PartialEq, Eq)]
pub enum RenderError {
    /// The library or the reader cannot be used now. Worth trying again later.
    Temporary(String),
    /// The engine is stopping.
    Stopped,
    /// This page cannot be drawn. The page has no text, and the job goes on.
    Page,
}

/// What the reader thread sends: the picture, or nothing.
type Sent = Result<RgbImage, RenderError>;

/// Draws page `page` (1-based) of `pdf`, using the library at `library`.
pub fn render_page(
    exe: &Path,
    library: &Path,
    pdf: &Path,
    page: u32,
    timeout: Duration,
) -> Result<RgbImage, RenderError> {
    render_page_until(exe, library, pdf, page, timeout, &Stopping::default())
}

/// `render_page`, giving up as soon as `stop` is set.
pub fn render_page_until(
    exe: &Path,
    library: &Path,
    pdf: &Path,
    page: u32,
    timeout: Duration,
    stop: &Stopping,
) -> Result<RgbImage, RenderError> {
    let Some(pdf_text) = pdf.to_str() else {
        return Err(RenderError::Page);
    };
    if pdf_text.contains('\0') {
        return Err(RenderError::Page);
    }
    let deadline = Instant::now() + timeout;
    let input = format!("{page}\n{pdf_text}\n");
    let args: [&OsStr; 2] = [OsStr::new(RENDER_FLAG), library.as_os_str()];
    let mut child = spawn(exe, &args, input.as_bytes())
        .map_err(|_| RenderError::Temporary(START_FAILED.into()))?;
    let Some(stdout) = child.stdout.take() else {
        kill(&mut child);
        return Err(RenderError::Temporary(START_FAILED.into()));
    };
    let (tx, rx) = mpsc::sync_channel::<Sent>(1);
    let reader = thread::spawn(move || {
        let _ = tx.send(read_picture(stdout));
    });
    let outcome = match receive(&rx, deadline, stop) {
        Ok(Ok(img)) => match wait_until(&mut child, deadline) {
            Some(status) if status.success() => Ok(img),
            _ => Err(RenderError::Page),
        },
        Ok(Err(error)) => Err(error),
        Err(GaveUp::Stopped) => Err(RenderError::Stopped),
        // Too slow, or the reader stopped without a picture.
        Err(GaveUp::TooLate | GaveUp::Closed) => Err(RenderError::Page),
    };
    if outcome.is_err() {
        kill(&mut child);
    } else {
        let _ = child.wait();
    }
    // Ends a reader that still has a picture to send.
    drop(rx);
    // The pipe is closed once the child is gone, so the reader cannot be left waiting.
    let _ = reader.join();
    outcome
}

/// Reads the header and the pixels. The size is checked before any memory is given to the
/// pixels, so a child cannot make the engine allocate more than `MAX_BYTES`.
fn read_picture(stdout: impl Read) -> Sent {
    let mut reader = BufReader::new(stdout);
    let line = read_line_capped(&mut reader, MAX_HEADER_BYTES)
        .ok()
        .flatten()
        .ok_or(RenderError::Page)?;
    let header: RenderHeader = serde_json::from_slice(&line).map_err(|_| RenderError::Page)?;
    if let Some(code) = header.error {
        return Err(if code == ERR_LIBRARY {
            RenderError::Temporary(LIBRARY_FAILED.into())
        } else {
            RenderError::Page
        });
    }
    let (Some(width), Some(height)) = (header.width, header.height) else {
        return Err(RenderError::Page);
    };
    let len = checked_len(width, height).ok_or(RenderError::Page)?;
    let mut rgb = vec![0u8; len];
    reader.read_exact(&mut rgb).map_err(|_| RenderError::Page)?;
    RgbImage::from_raw(width, height, rgb).ok_or(RenderError::Page)
}

/// The number of RGB bytes of a picture of this size, or None if the size is not allowed.
pub fn checked_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return None;
    }
    let len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(3)?;
    (len <= MAX_BYTES).then_some(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_checked_before_any_memory_is_given() {
        assert_eq!(checked_len(1, 1), Some(3));
        assert_eq!(checked_len(MAX_SIDE, MAX_SIDE), Some(MAX_BYTES));
        assert_eq!(checked_len(0, 10), None);
        assert_eq!(checked_len(10, 0), None);
        assert_eq!(checked_len(MAX_SIDE + 1, 1), None);
        assert_eq!(checked_len(u32::MAX, u32::MAX), None);
    }
}
