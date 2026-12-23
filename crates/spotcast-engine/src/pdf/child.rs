//! The child side: reads one PDF with pdfium and prints its pages. It runs as
//! `spotcastd --read-pdf LIBRARY`, with the PDF's path on stdin. It prints nothing to
//! stderr, so that no path or text can leak into a log.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use pdfium_render::prelude::*;
use spotcast_platform::memory::{limit_address_space, make_not_dumpable};

use super::protocol::{ERR_DAMAGED, ERR_ENCRYPTED, ERR_LIBRARY, ERR_PAGE, Line, RenderHeader};
use super::render::{MAX_DPI, MAX_SIDE};

/// The path is read from stdin, which is capped here. A real path is far shorter.
const MAX_PATH_BYTES: u64 = 64 * 1024;
/// Pages with fewer non-space characters than this may be scanned.
const SCANNED_CHARS: usize = 16;
/// The most address space the child may use, set after the child is made not dumpable. A PDF that makes pdfium
/// allocate without end fails in the child, and the engine only loses that one file.
pub const MEMORY_LIMIT: u64 = 1 << 30;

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
    // First of all: a crash must not write this file's contents to a dump.
    if make_not_dumpable().is_err() {
        return ExitCode::FAILURE;
    }
    std::panic::set_hook(Box::new(|_| {}));
    if limit_address_space(MEMORY_LIMIT).is_err() {
        return ExitCode::FAILURE;
    }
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
    let document = pdfium.load_pdf_from_file(path, None).map_err(|e| match e {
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

/// Runs the child that renders one page: `spotcastd --render-pdf-page LIBRARY`. Stdin holds
/// the page number (1-based) on the first line, then the path of the PDF on the next. The
/// output is a `RenderHeader` line, then the RGB pixels, or an error line. Nothing goes to
/// stderr.
pub fn render(library: &OsStr) -> ExitCode {
    // First of all: a crash must not write this file's contents to a dump.
    if make_not_dumpable().is_err() {
        return ExitCode::FAILURE;
    }
    std::panic::set_hook(Box::new(|_| {}));
    if limit_address_space(MEMORY_LIMIT).is_err() {
        return ExitCode::FAILURE;
    }
    let mut input = String::new();
    if io::stdin()
        .take(MAX_PATH_BYTES)
        .read_to_string(&mut input)
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    let Some((page, path)) = parse_render_input(&input) else {
        return ExitCode::FAILURE;
    };
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match render_page(library, path, page) {
        Ok(page) => {
            let header = RenderHeader::size(page.width, page.height);
            if write_header(&mut out, &header).is_err() || out.write_all(&page.rgb).is_err() {
                return ExitCode::FAILURE;
            }
            if out.flush().is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(code) => {
            let _ = write_header(&mut out, &RenderHeader::error(code));
            ExitCode::FAILURE
        }
    }
}

/// The page number and the path from the stdin of the render child.
fn parse_render_input(input: &str) -> Option<(u32, &str)> {
    let (number, rest) = input.split_once('\n')?;
    let page: u32 = number.trim().parse().ok()?;
    let path = rest.strip_suffix('\n').unwrap_or(rest);
    (page >= 1).then_some((page, path))
}

/// One rendered page: its size and its pixels as RGB.
struct Rendered {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

/// Draws one page at most `MAX_SIDE` pixels on its longer side, and at most `MAX_DPI`. The
/// error is the code to tell the parent. Page rotation is applied by pdfium, since the page
/// size it reports is the one after rotation.
fn render_page(library: &OsStr, path: &str, page: u32) -> Result<Rendered, &'static str> {
    let bindings = Pdfium::bind_to_library(library).map_err(|_| ERR_LIBRARY)?;
    let pdfium = Pdfium::new(bindings);
    let document = pdfium
        .load_pdf_from_file(path, None)
        .map_err(|_| ERR_PAGE)?;
    let index = i32::try_from(page - 1).map_err(|_| ERR_PAGE)?;
    let pdf_page = document.pages().get(index).map_err(|_| ERR_PAGE)?;
    let (width_pt, height_pt) = (pdf_page.width().value, pdf_page.height().value);
    if !(width_pt.is_finite() && height_pt.is_finite() && width_pt > 0.0 && height_pt > 0.0) {
        return Err(ERR_PAGE);
    }
    let scale = (MAX_DPI / 72.0).min(MAX_SIDE as f32 / width_pt.max(height_pt));
    let target_w = (width_pt * scale).round().clamp(1.0, MAX_SIDE as f32) as i32;
    let target_h = (height_pt * scale).round().clamp(1.0, MAX_SIDE as f32) as i32;
    let config = PdfRenderConfig::new().set_target_size(target_w, target_h);
    let bitmap = pdf_page.render_with_config(&config).map_err(|_| ERR_PAGE)?;
    let (width, height) = (bitmap.width(), bitmap.height());
    let rgba = bitmap.as_rgba_bytes();
    let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
        return Err(ERR_PAGE);
    };
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or(ERR_PAGE)?;
    if pixels == 0 || rgba.len() != pixels.checked_mul(4).ok_or(ERR_PAGE)? {
        return Err(ERR_PAGE);
    }
    let rgb = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| [px[0], px[1], px[2]])
        .collect();
    Ok(Rendered { width, height, rgb })
}

fn write_header(out: &mut impl Write, header: &RenderHeader) -> Result<(), Stop> {
    let mut json = serde_json::to_string(header).map_err(|_| Stop::Output)?;
    json.push('\n');
    out.write_all(json.as_bytes()).map_err(|_| Stop::Output)
}
