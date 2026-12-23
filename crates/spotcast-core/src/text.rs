//! Reads text files into sections for the keyword index. See "Jobs" and "Searching"
//! in `docs/ENGINE.md`.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use rusqlite::{Transaction, params};
use sha2::{Digest, Sha256};

use crate::db::Database;
use crate::documents::{self, TextFormat};
use crate::embed;
use crate::error::Result;
use crate::jobs::{self, JobKind};
use crate::office::{self, Limits, OfficeError};
use crate::queue::{ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_platform::regular::open_regular;

/// Larger files are not read. Their old sections are removed.
pub const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
/// The longest section that is stored, in bytes.
pub const SECTION_BYTES: usize = 32 * 1024;

/// Highlight markers for search. Control characters never reach the stored text.
pub(crate) const MARK_START: char = '\u{1}';
pub(crate) const MARK_END: char = '\u{2}';

const SNIFF_BYTES: usize = 8 * 1024;
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16_LE_BOM: &[u8] = &[0xFF, 0xFE];
const UTF16_BE_BOM: &[u8] = &[0xFE, 0xFF];

/// Indexes the text of a file, in sections of at most `SECTION_BYTES`. Word and PowerPoint
/// files are read by the `office` readers. The database is kept so that the old text of a
/// document that can no longer be read is removed.
pub struct TextHandler {
    db: Arc<Database>,
}

impl TextHandler {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    fn process(&self, job: &ClaimedJob) -> std::result::Result<SaveFn, JobError> {
        match TextFormat::of(job.file.kind, job.file.size, &job.file.name) {
            Some(format @ (TextFormat::Docx | TextFormat::Pptx)) => {
                self.process_office(job, format)
            }
            _ => process_plain(job),
        }
    }

    fn process_office(
        &self,
        job: &ClaimedJob,
        format: TextFormat,
    ) -> std::result::Result<SaveFn, JobError> {
        let id = job.file.id;
        let path = Path::new(&job.file.path);
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) => return io_outcome(&e).map(|_| nothing()),
        };
        if !meta.is_file() {
            return Ok(saved(id, None, Vec::new()));
        }
        // A pipe that replaced the file must not block the open.
        let mut file = match open_regular(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                return Ok(saved(id, None, Vec::new()));
            }
            Err(e) => return io_outcome(&e).map(|_| nothing()),
        };
        let hash = match hash_stream(&mut file) {
            Ok(hash) => hash,
            Err(e) => return io_outcome(&e).map(|_| nothing()),
        };
        if let Err(e) = file.seek(SeekFrom::Start(0)) {
            return io_outcome(&e).map(|_| nothing());
        }
        let limits = Limits::DEFAULT;
        let read = match format {
            TextFormat::Pptx => office::pptx::read(file, &limits),
            _ => office::docx::read(file, &limits),
        };
        match read {
            Ok(sections) => Ok(saved(id, Some(hash), sections)),
            Err(OfficeError::Io(e)) => io_outcome(&e).map(|_| nothing()),
            Err(e) => {
                // The old text must not stay searchable once the file cannot be read.
                let cleared = self.db.write(|tx| clear(tx, id));
                if cleared.is_err() {
                    return Err(JobError::Temporary(
                        "the old text of the document could not be removed".into(),
                    ));
                }
                Err(JobError::Permanent(e.to_string()))
            }
        }
    }
}

impl JobHandler for TextHandler {
    fn kind(&self) -> JobKind {
        JobKind::Text
    }

    fn max_batch(&self) -> usize {
        16
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>> {
        jobs.iter().map(|job| self.process(job)).collect()
    }
}

/// The SHA-256 of a file, read in pieces.
fn hash_stream(file: &mut File) -> io::Result<Vec<u8>> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf)? {
            0 => break,
            n => hasher.update(&buf[..n]),
        }
    }
    Ok(hasher.finalize().to_vec())
}

fn saved(file_id: i64, hash: Option<Vec<u8>>, sections: Vec<Section>) -> SaveFn {
    Box::new(move |tx| store(tx, file_id, hash.as_deref(), &sections))
}

/// One piece of a file's text. Plain text has lines. Documents have pages or headings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Section {
    /// 1-based number of the line where the section starts. None for documents.
    pub start_line: Option<u32>,
    /// The page of a PDF or the slide of a presentation, as numbered in the document.
    pub page: Option<u32>,
    pub heading: Option<String>,
    pub text: String,
}

/// The sections of one page, slide or chapter of a document. The text is cleaned, and cut
/// only where it is longer than `SECTION_BYTES`. Text with nothing but white space gives none.
pub fn document_sections(page: Option<u32>, heading: Option<&str>, text: &str) -> Vec<Section> {
    let text = clean(text);
    if text.trim().is_empty() {
        return Vec::new();
    }
    let heading = heading
        .map(|h| clean(h).split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|h| !h.is_empty());
    section_ranges(&text)
        .into_iter()
        .map(|range| Section {
            start_line: None,
            page,
            heading: heading.clone(),
            text: text[range].to_string(),
        })
        .collect()
}

/// What a file's bytes turned into. `hash` is `None` when the file was too big or not
/// a regular file, so its contents are not known.
#[derive(Debug, Default, PartialEq, Eq)]
struct Parsed {
    hash: Option<Vec<u8>>,
    sections: Vec<Section>,
}

/// What reading a file found.
enum Content {
    /// The file no longer exists. The scanner removes its entry.
    Gone,
    NotRegular,
    TooBig,
    Bytes(Vec<u8>),
}

fn process_plain(job: &ClaimedJob) -> std::result::Result<SaveFn, JobError> {
    let id = job.file.id;
    let parsed = match load(Path::new(&job.file.path))? {
        Content::Gone => return Ok(nothing()),
        Content::NotRegular | Content::TooBig => Parsed::default(),
        Content::Bytes(bytes) => parse_bytes(&bytes),
    };
    Ok(Box::new(move |tx| {
        store(tx, id, parsed.hash.as_deref(), &parsed.sections)
    }))
}

fn nothing() -> SaveFn {
    Box::new(|_| Ok(()))
}

/// Reads at most `MAX_TEXT_BYTES + 1` bytes. The metadata is checked first, so a named
/// pipe or device is never opened.
fn load(path: &Path) -> std::result::Result<Content, JobError> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) => return io_outcome(&e),
    };
    if !meta.is_file() {
        return Ok(Content::NotRegular);
    }
    if meta.len() > MAX_TEXT_BYTES {
        return Ok(Content::TooBig);
    }
    let file = match open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Ok(Content::NotRegular),
        Err(e) => return io_outcome(&e),
    };
    let mut bytes = Vec::new();
    if let Err(e) = file.take(MAX_TEXT_BYTES + 1).read_to_end(&mut bytes) {
        return io_outcome(&e);
    }
    if bytes.len() as u64 > MAX_TEXT_BYTES {
        return Ok(Content::TooBig);
    }
    Ok(Content::Bytes(bytes))
}

/// Maps an I/O error to a job outcome. Messages never include the path or the contents.
fn io_outcome(e: &io::Error) -> std::result::Result<Content, JobError> {
    match e.kind() {
        io::ErrorKind::NotFound => Ok(Content::Gone),
        io::ErrorKind::PermissionDenied => Err(JobError::Permanent(
            "the file cannot be read: permission denied".into(),
        )),
        kind => Err(JobError::Temporary(format!(
            "the file could not be read ({kind:?})"
        ))),
    }
}

fn parse_bytes(bytes: &[u8]) -> Parsed {
    let hash = Sha256::digest(bytes).to_vec();
    let sections = decode(bytes)
        .map(|text| split_sections(&clean(&text)))
        .unwrap_or_default();
    Parsed {
        hash: Some(hash),
        sections,
    }
}

/// Replaces the sections and the content hash of a file. Nothing changes if the content
/// hash is the same. `hash` is `None` when the contents are not known.
pub fn store(
    tx: &Transaction<'_>,
    file_id: i64,
    hash: Option<&[u8]>,
    sections: &[Section],
) -> Result<()> {
    let current: Option<Vec<u8>> = tx.query_row(
        "SELECT content_hash FROM files WHERE id = ?1",
        [file_id],
        |row| row.get(0),
    )?;
    if current.as_deref() == hash {
        return Ok(());
    }
    tx.execute("DELETE FROM sections WHERE file_id = ?1", [file_id])?;
    // The passages were cut from the old sections, so the file must be embedded again.
    embed::forget(tx, file_id)?;
    if !sections.is_empty() {
        jobs::enqueue(tx, file_id, JobKind::Embed, embed::JOB_PRIORITY)?;
    }
    for (ord, section) in sections.iter().enumerate() {
        tx.execute(
            "INSERT INTO sections (file_id, ord, start_line, page, heading, text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                file_id,
                i64::try_from(ord).unwrap_or(i64::MAX),
                section.start_line,
                section.page,
                section.heading,
                section.text
            ],
        )?;
    }
    tx.execute(
        "UPDATE files SET content_hash = ?1 WHERE id = ?2",
        params![hash, file_id],
    )?;
    Ok(())
}

/// Removes the sections and the content hash of a file that can no longer be read.
pub fn clear(tx: &Transaction<'_>, file_id: i64) -> Result<()> {
    tx.execute("DELETE FROM sections WHERE file_id = ?1", [file_id])?;
    embed::forget(tx, file_id)?;
    documents::clear_scanned_pages(tx, file_id)?;
    tx.execute(
        "UPDATE files SET content_hash = NULL WHERE id = ?1",
        [file_id],
    )?;
    Ok(())
}

/// The sections that the text reader makes of the bytes of a file. Empty if they are not
/// text. It is the reader that the engine runs, without the database, for tests and tools.
pub fn sections_of_bytes(bytes: &[u8]) -> Vec<Section> {
    parse_bytes(bytes).sections
}

/// The text of the bytes, or `None` if they do not look like text.
fn decode(bytes: &[u8]) -> Option<String> {
    let text = if let Some(rest) = bytes.strip_prefix(UTF16_LE_BOM) {
        decode_utf16(rest, false)
    } else if let Some(rest) = bytes.strip_prefix(UTF16_BE_BOM) {
        decode_utf16(rest, true)
    } else {
        let head = &bytes[..bytes.len().min(SNIFF_BYTES)];
        if head.contains(&0) {
            return None;
        }
        let body = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
        String::from_utf8_lossy(body).into_owned()
    };
    mostly_text(&text).then_some(text)
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs
        .iter()
        .map(|&pair| {
            if big_endian {
                u16::from_be_bytes(pair)
            } else {
                u16::from_le_bytes(pair)
            }
        })
        .collect();
    let mut text = String::from_utf16_lossy(&units);
    if bytes.len() % 2 == 1 {
        text.push('\u{FFFD}');
    }
    text
}

/// Text with at most a tenth of its characters as replacement characters.
fn mostly_text(text: &str) -> bool {
    let total = text.chars().count();
    let replaced = text.chars().filter(|&c| c == '\u{FFFD}').count();
    replaced * 10 <= total
}

/// Line ends become `\n`. Control characters other than tab and newline become spaces.
fn clean(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .map(|c| {
            if c.is_control() && c != '\t' && c != '\n' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn split_sections(text: &str) -> Vec<Section> {
    let mut line = 1u32;
    section_ranges(text)
        .into_iter()
        .map(|range| {
            let section = Section {
                start_line: Some(line),
                text: text[range.clone()].to_string(),
                ..Section::default()
            };
            let newlines = text[range].matches('\n').count();
            line = line.saturating_add(u32::try_from(newlines).unwrap_or(u32::MAX));
            section
        })
        .collect()
}

fn section_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let end = section_end(text, start);
        ranges.push(start..end);
        start = end;
    }
    ranges
}

/// The end of the section that begins at `start`. It ends after the last line end that
/// fits. A line that is too long to fit is cut after its last white space, if any.
fn section_end(text: &str, start: usize) -> usize {
    if text.len() - start <= SECTION_BYTES {
        return text.len();
    }
    let mut limit = start + SECTION_BYTES;
    while !text.is_char_boundary(limit) {
        limit -= 1;
    }
    let window = &text[start..limit];
    if let Some(i) = window.rfind('\n') {
        return start + i + 1;
    }
    match window.char_indices().rev().find(|(_, c)| c.is_whitespace()) {
        Some((i, c)) => start + i + c.len_utf8(),
        None => limit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(sections: &[Section]) -> String {
        sections.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn utf8_with_and_without_bom() {
        assert_eq!(decode(b"hi there").as_deref(), Some("hi there"));
        assert_eq!(decode(b"\xEF\xBB\xBFhi").as_deref(), Some("hi"));
        assert_eq!(decode("héllo".as_bytes()).as_deref(), Some("héllo"));
    }

    #[test]
    fn utf16_needs_a_bom() {
        let le: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("ok é".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode(&le).as_deref(), Some("ok é"));
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("ok é".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode(&be).as_deref(), Some("ok é"));
        // Without a BOM, NUL bytes mean binary.
        assert_eq!(decode(b"h\0i\0"), None);
    }

    #[test]
    fn odd_utf16_byte_count_loses_nothing_else() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend("ab".repeat(20).encode_utf16().flat_map(u16::to_le_bytes));
        bytes.push(0x41);
        assert_eq!(decode(&bytes), Some(format!("{}\u{FFFD}", "ab".repeat(20))));
    }

    #[test]
    fn binary_and_mostly_invalid_are_not_text() {
        assert_eq!(decode(b"PK\x03\x04\0\0binary"), None);
        assert_eq!(decode(&[0x80; 50]), None);
        // One bad byte in ten characters is still text.
        let mut mostly = b"0123456789".to_vec();
        mostly.push(0xFF);
        assert!(decode(&mostly).is_some());
    }

    #[test]
    fn empty_is_text_with_no_sections() {
        assert_eq!(decode(b"").as_deref(), Some(""));
        let parsed = parse_bytes(b"");
        assert!(parsed.sections.is_empty());
        assert!(parsed.hash.is_some());
    }

    #[test]
    fn line_ends_and_control_characters() {
        assert_eq!(clean("a\r\nb\rc\n"), "a\nb\nc\n");
        assert_eq!(clean("a\r\r\nb"), "a\n\nb");
        assert_eq!(clean("x\u{7}y\tz\u{85}"), "x y\tz ");
    }

    #[test]
    fn small_text_is_one_section() {
        let sections = split_sections("one\ntwo\n");
        assert_eq!(
            sections,
            [Section {
                start_line: Some(1),
                text: "one\ntwo\n".into(),
                ..Section::default()
            }]
        );
    }

    #[test]
    fn sections_join_back_and_start_on_the_right_line() {
        let text: String = (0..200)
            .map(|i| format!("{i:04}{}\n", "x".repeat(900)))
            .collect();
        let sections = split_sections(&text);
        assert!(sections.len() > 1);
        assert_eq!(joined(&sections), text);
        let mut line = 1;
        for section in &sections {
            assert!(section.text.len() <= SECTION_BYTES);
            assert_eq!(section.start_line, Some(line));
            line += section.text.matches('\n').count() as u32;
        }
    }

    #[test]
    fn one_long_line_is_split_on_white_space() {
        let text = "word ".repeat(20_000);
        let sections = split_sections(&text);
        assert_eq!(joined(&sections), text);
        assert!(sections.iter().all(|s| s.text.len() <= SECTION_BYTES));
        assert!(sections.iter().all(|s| s.start_line == Some(1)));
        // Each cut follows a space, so no word is broken.
        assert!(
            sections[..sections.len() - 1]
                .iter()
                .all(|s| s.text.ends_with(' '))
        );
    }

    #[test]
    fn long_line_without_spaces_splits_on_char_boundaries() {
        let text = "é".repeat(40_000);
        let sections = split_sections(&text);
        assert_eq!(joined(&sections), text);
        assert!(sections.iter().all(|s| s.text.len() <= SECTION_BYTES));
    }

    #[test]
    fn start_line_is_right_after_a_split_long_line() {
        let text = format!("x\n{}\nend", "a".repeat(70_000));
        let sections = split_sections(&text);
        assert_eq!(joined(&sections), text);
        let mut offset = 0;
        for section in &sections {
            let expected = 1 + text[..offset].matches('\n').count() as u32;
            assert_eq!(section.start_line, Some(expected));
            offset += section.text.len();
        }
        // The tail of the long line and the last line all start on line 2.
        assert!(sections[1..].iter().all(|s| s.start_line == Some(2)));
    }

    #[test]
    fn a_long_page_keeps_its_number_and_heading_and_loses_nothing() {
        let text = "word ".repeat(10_000);
        let sections = document_sections(Some(7), Some(" Two\n lines "), &text);
        assert!(sections.len() > 1);
        assert_eq!(joined(&sections), text);
        for section in &sections {
            assert_eq!(section.page, Some(7));
            assert_eq!(section.heading.as_deref(), Some("Two lines"));
            assert_eq!(section.start_line, None);
        }
        assert!(document_sections(Some(1), Some("x"), " \n\t").is_empty());
    }

    #[test]
    fn io_errors_map_to_outcomes() {
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(matches!(io_outcome(&denied), Err(JobError::Permanent(_))));
        let other = io::Error::from(io::ErrorKind::Other);
        assert!(matches!(io_outcome(&other), Err(JobError::Temporary(_))));
        let gone = io::Error::from(io::ErrorKind::NotFound);
        assert!(matches!(io_outcome(&gone), Ok(Content::Gone)));
    }
}
