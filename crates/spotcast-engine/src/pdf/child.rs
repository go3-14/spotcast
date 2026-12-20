//! The child side: reads one PDF with pdfium and prints its pages. It runs as
//! `spotcastd --read-pdf LIBRARY`, with the PDF's path on stdin. It prints nothing to
//! stderr, so that no path or text can leak into a log.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use pdfium_render::prelude::*;

use super::protocol::{ERR_DAMAGED, ERR_ENCRYPTED, ERR_LIBRARY, Line};

/// The path is read from stdin, which is capped here. A real path is far shorter.
const MAX_PATH_BYTES: u64 = 64 * 1024;
/// Pages with fewer non-space characters than this may be scanned.
const SCANNED_CHARS: usize = 16;

/// Why the child stopped before the end of the document.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Library,
    Encrypted,
    Damaged,
    /// The output could not be written, so there is nobody to tell.
    Output,
}

/// Runs the child. Returns the exit code; the parent reads the answer from stdout.
pub fn run(library: &OsStr) -> ExitCode {
    // A panic must not print its message, which can contain text from the file. The
    // process then exits without the `done` line, and the parent reports the crash.
    std::panic::set_hook(Box::new(|_| {}));
    let mut path = String::new();
    let read = io::stdin().take(MAX_PATH_BYTES).read_to_string(&mut path);
    if read.is_err() {
        return ExitCode::FAILURE;
    }
    let path = path.trim_end_matches(['\r', '\n']);
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match read_pages(library, path, &mut out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Stop::Output) => ExitCode::FAILURE,
        Err(stop) => {
            let code = match stop {
                Stop::Library => ERR_LIBRARY,
                Stop::Encrypted => ERR_ENCRYPTED,
                _ => ERR_DAMAGED,
            };
            let _ = write_line(&mut out, &Line::error(code));
            ExitCode::FAILURE
        }
    }
}

fn read_pages(library: &OsStr, path: &str, out: &mut impl Write) -> Result<(), Stop> {
    let bindings = Pdfium::bind_to_library(library).map_err(|_| Stop::Library)?;
    let pdfium = Pdfium::new(bindings);
    let document = pdfium
        .load_pdf_from_file(path, None)
        .map_err(|e| match e {
            PdfiumError::PdfiumLibraryInternalError(
                PdfiumInternalError::PasswordError | PdfiumInternalError::SecurityError,
            ) => Stop::Encrypted,
            _ => Stop::Damaged,
        })?;
    let pages = document.pages();
    let count = pages.len();
    let mut failed = 0u32;
    for index in 0..count {
        let number = u32::try_from(index).unwrap_or(u32::MAX - 1) + 1;
        // A page that cannot be read counts as empty. A document where every page fails
        // is damaged.
        let (text, scanned) = match pages.get(index) {
            Ok(page) => match page_text(&page) {
                Ok(found) => found,
                Err(_) => {
                    failed += 1;
                    (String::new(), false)
                }
            },
            Err(_) => {
                failed += 1;
                (String::new(), false)
            }
        };
        write_line(out, &Line::page(number, text, scanned))?;
    }
    if count > 0 && failed == u32::try_from(count).unwrap_or(0) {
        return Err(Stop::Damaged);
    }
    write_line(out, &Line::done())
}

/// The text of a page, with words joined across line ends, and whether it looks scanned.
fn page_text(page: &PdfPage) -> Result<(String, bool), PdfiumError> {
    let raw = page.text()?.all();
    let text = join_hyphenated(&raw);
    let letters = text.chars().filter(|c| !c.is_whitespace()).count();
    let scanned = letters < SCANNED_CHARS && covered_by_picture(page);
    Ok((text, scanned))
}

/// True if one picture covers at least half of the page.
fn covered_by_picture(page: &PdfPage) -> bool {
    let area = page.width().value * page.height().value;
    if area <= 0.0 {
        return false;
    }
    let mut biggest = 0.0f32;
    for object in page.objects().iter() {
        if object.as_image_object().is_none() {
            continue;
        }
        if let Ok(bounds) = object.bounds() {
            let size = bounds.width().value * bounds.height().value;
            biggest = biggest.max(size);
        }
    }
    biggest >= area * 0.5
}

/// Pdfium drops the hyphen of a word that is split over two lines, and marks the line end
/// with U+0002 (seen as "exam" U+0002 "ple"). Removing the marker joins the two halves, so
/// that the whole word can be searched. Other line ends are left alone.
fn join_hyphenated(text: &str) -> String {
    text.replace('\u{2}', "")
}

fn write_line(out: &mut impl Write, line: &Line) -> Result<(), Stop> {
    let mut json = serde_json::to_string(line).map_err(|_| Stop::Output)?;
    json.push('\n');
    out.write_all(json.as_bytes()).map_err(|_| Stop::Output)?;
    out.flush().map_err(|_| Stop::Output)
}
