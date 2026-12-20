//! Reads the text of Word (DOCX) and PowerPoint (PPTX) files. Both are zip archives of XML
//! parts. The file is read from disk with seeking, nothing is extracted to disk, and every
//! part is read through a counter, so a file that lies about its sizes is still stopped.
//! See "Documents" in `docs/ENGINE.md`.

pub mod docx;
pub mod pptx;

use std::fmt;
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom};

use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::Event as XmlEvent;
use quick_xml::name::ResolveResult;
use quick_xml::{NsReader, XmlVersion};
use zip::ZipArchive;
use zip::result::ZipError;

/// The limits of one document. A struct, so that tests can make them small.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_entries: usize,
    /// Decompressed bytes of one part.
    pub max_part_bytes: u64,
    /// Decompressed bytes of all parts of one document.
    pub max_total_bytes: u64,
    /// Bytes of text read from the XML of one document.
    pub max_text_bytes: u64,
    /// The deepest XML nesting that is read.
    pub max_depth: usize,
}

impl Limits {
    pub const DEFAULT: Limits = Limits {
        max_entries: 20_000,
        max_part_bytes: 32 * 1024 * 1024,
        max_total_bytes: 128 * 1024 * 1024,
        max_text_bytes: 32 * 1024 * 1024,
        max_depth: 256,
    };
}

/// Why a document could not be read. The messages never name the file or its contents.
#[derive(Debug)]
pub enum OfficeError {
    /// Encrypted Office files are an OLE container, not a zip archive.
    Protected,
    TooLarge,
    Damaged,
    /// The file could not be read. The kind says what went wrong.
    Io(io::Error),
}

impl fmt::Display for OfficeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OfficeError::Protected => f.write_str("the document is protected by a password"),
            OfficeError::TooLarge => f.write_str("the document is too large to read safely"),
            OfficeError::Damaged => f.write_str("the document is damaged and cannot be read"),
            OfficeError::Io(e) => write!(f, "the document could not be read ({:?})", e.kind()),
        }
    }
}

pub type Result<T> = std::result::Result<T, OfficeError>;

/// The marker in the I/O errors that the counter makes, so a limit is not mistaken for a
/// failed disk.
#[derive(Debug)]
struct LimitHit;

impl fmt::Display for LimitHit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a limit was reached")
    }
}

impl std::error::Error for LimitHit {}

const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

// Namespaces. Each list has the transitional and the strict OOXML form.
const W_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "http://purl.oclc.org/ooxml/wordprocessingml/main",
];
const P_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/presentationml/2006/main",
    "http://purl.oclc.org/ooxml/presentationml/main",
];
const A_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];
const R_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];
const MC_NS: &[&str] = &["http://schemas.openxmlformats.org/markup-compatibility/2006"];
/// Attributes without a prefix, and elements of the package relationships.
const NO_NS: &[&str] = &[""];

/// A qualified name: the namespace URI (empty when there is none) and the local name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Name {
    pub ns: String,
    pub local: String,
}

impl Name {
    fn is(&self, local: &str, namespaces: &[&str]) -> bool {
        self.local == local && namespaces.contains(&self.ns.as_str())
    }
}

#[derive(Debug)]
pub(crate) struct Element {
    pub name: Name,
    pub attrs: Vec<(Name, String)>,
}

impl Element {
    /// The value of an attribute, found by local name and namespace.
    pub fn attr(&self, local: &str, namespaces: &[&str]) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(name, _)| name.is(local, namespaces))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug)]
pub(crate) enum Event {
    Start(Element),
    /// An empty element is given as a start and an end.
    End(Name),
    Text(String),
}

fn ns_of(resolved: &ResolveResult<'_>) -> String {
    match resolved {
        ResolveResult::Bound(ns) => String::from(ns.as_ref()),
        _ => String::new(),
    }
}

fn local_of(name: quick_xml::name::LocalName<'_>) -> String {
    String::from(name.as_ref())
}

/// Turns the XML of one part into events. Entities and character references are decoded
/// here. Text is counted, and nesting deeper than the limit is refused.
pub(crate) struct Walker<'p> {
    reader: NsReader<Box<dyn BufRead + 'p>>,
    buf: Vec<u8>,
    depth: usize,
    max_depth: usize,
    text_used: &'p mut u64,
    max_text: u64,
}

impl<'p> Walker<'p> {
    fn new(input: Box<dyn BufRead + 'p>, limits: &Limits, text_used: &'p mut u64) -> Self {
        let mut reader = NsReader::from_reader(input);
        reader.config_mut().expand_empty_elements = true;
        Self {
            reader,
            buf: Vec::new(),
            depth: 0,
            max_depth: limits.max_depth,
            text_used,
            max_text: limits.max_text_bytes,
        }
    }

    fn count_text(&mut self, len: usize) -> Result<()> {
        *self.text_used = self.text_used.saturating_add(len as u64);
        if *self.text_used > self.max_text {
            return Err(OfficeError::TooLarge);
        }
        Ok(())
    }

    /// The next event, or None at the end. Entities are not expanded beyond the five
    /// predefined ones and numeric references, so a document cannot grow by its own rules.
    pub fn next(&mut self) -> Result<Option<Event>> {
        loop {
            self.buf.clear();
            let (ns, event) = self
                .reader
                .read_resolved_event_into(&mut self.buf)
                .map_err(xml_error)?;
            match event {
                XmlEvent::Start(start) => {
                    let ns = ns_of(&ns);
                    self.depth += 1;
                    if self.depth > self.max_depth {
                        return Err(OfficeError::Damaged);
                    }
                    let name = Name {
                        ns,
                        local: local_of(start.local_name()),
                    };
                    let mut attrs = Vec::new();
                    for attr in start.attributes() {
                        let attr = attr.map_err(|_| OfficeError::Damaged)?;
                        let (attr_ns, local) = self.reader.resolver().resolve_attribute(attr.key);
                        let attr_name = Name {
                            ns: ns_of(&attr_ns),
                            local: local_of(local),
                        };
                        let value = attr
                            .normalized_value(XmlVersion::Explicit1_0)
                            .map_err(|_| OfficeError::Damaged)?
                            .into_owned();
                        attrs.push((attr_name, value));
                    }
                    return Ok(Some(Event::Start(Element { name, attrs })));
                }
                XmlEvent::End(end) => {
                    let name = Name {
                        ns: ns_of(&ns),
                        local: local_of(end.local_name()),
                    };
                    self.depth = self.depth.saturating_sub(1);
                    return Ok(Some(Event::End(name)));
                }
                XmlEvent::Text(text) => {
                    let text = text.xml_content(XmlVersion::Explicit1_0).into_owned();
                    self.count_text(text.len())?;
                    return Ok(Some(Event::Text(text)));
                }
                XmlEvent::CData(data) => {
                    let text = data.xml_content(XmlVersion::Explicit1_0).into_owned();
                    self.count_text(text.len())?;
                    return Ok(Some(Event::Text(text)));
                }
                XmlEvent::GeneralRef(reference) => {
                    let text = if let Some(c) = reference
                        .resolve_char_ref()
                        .map_err(|_| OfficeError::Damaged)?
                    {
                        c.to_string()
                    } else {
                        let name = reference.xml10_content();
                        // Entities declared in a DTD are not expanded: they are unknown here.
                        resolve_predefined_entity(&name)
                            .ok_or(OfficeError::Damaged)?
                            .to_string()
                    };
                    self.count_text(text.len())?;
                    return Ok(Some(Event::Text(text)));
                }
                XmlEvent::Eof => return Ok(None),
                _ => {}
            }
        }
    }
}

fn xml_error(e: quick_xml::Error) -> OfficeError {
    match e {
        quick_xml::Error::Io(e) => io_error(&e),
        _ => OfficeError::Damaged,
    }
}

/// Maps an I/O error from reading a part. A limit stays a limit, bad compressed data is
/// damage, and anything else is kept as the kind of the error.
fn io_error(e: &io::Error) -> OfficeError {
    if e.get_ref().is_some_and(|inner| inner.is::<LimitHit>()) {
        OfficeError::TooLarge
    } else if e.kind() == io::ErrorKind::InvalidData {
        OfficeError::Damaged
    } else {
        OfficeError::Io(io::Error::new(e.kind(), "the file could not be read"))
    }
}

fn zip_error(e: ZipError) -> OfficeError {
    match e {
        ZipError::Io(e) => io_error(&e),
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => OfficeError::Protected,
        _ => OfficeError::Damaged,
    }
}

/// Counts the bytes of one part as they are decompressed. Stops when a part or the whole
/// document is over its limit.
struct Counted<'p, R: Read> {
    inner: R,
    part: u64,
    max_part: u64,
    total: &'p mut u64,
    max_total: u64,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.part += n as u64;
        if self.part > self.max_part || self.total.saturating_add(n as u64) > self.max_total {
            return Err(io::Error::other(LimitHit));
        }
        *self.total += n as u64;
        Ok(n)
    }
}

/// One relationship of a part. `target` is None for an external link, which is never followed.
#[derive(Debug, Clone)]
pub(crate) struct Relationship {
    pub id: String,
    pub kind: String,
    pub target: Option<String>,
}

/// An open archive with its limits and running counts.
pub(crate) struct Package<R: Read + Seek + 'static> {
    zip: ZipArchive<R>,
    limits: Limits,
    read_total: u64,
    text_used: u64,
}

impl<R: Read + Seek + 'static> Package<R> {
    pub fn open(mut input: R, limits: Limits) -> Result<Self> {
        let mut magic = [0u8; 8];
        let mut filled = 0;
        while filled < magic.len() {
            match input.read(&mut magic[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) => return Err(io_error(&e)),
            }
        }
        if filled == magic.len() && magic == OLE_MAGIC {
            return Err(OfficeError::Protected);
        }
        input.seek(SeekFrom::Start(0)).map_err(|e| io_error(&e))?;
        let zip = ZipArchive::new(input).map_err(zip_error)?;
        // The sizes in the headers are not trusted, but the number of entries is read
        // from the central directory and is checked before any part is opened.
        if zip.len() > limits.max_entries {
            return Err(OfficeError::TooLarge);
        }
        Ok(Self {
            zip,
            limits,
            read_total: 0,
            text_used: 0,
        })
    }

    pub fn has(&self, name: &str) -> bool {
        self.zip.index_for_name(name).is_some()
    }

    /// A part as XML events. The part is read in pieces, never whole, unless it is UTF-16,
    /// which is turned into UTF-8 first.
    pub fn xml(&mut self, name: &str) -> Result<Walker<'_>> {
        let Package {
            zip,
            limits,
            read_total,
            text_used,
        } = self;
        let index = zip.index_for_name(name).ok_or(OfficeError::Damaged)?;
        let entry = zip.by_index(index).map_err(zip_error)?;
        let counted = Counted {
            inner: entry,
            part: 0,
            max_part: limits.max_part_bytes,
            total: read_total,
            max_total: limits.max_total_bytes,
        };
        let mut input = BufReader::new(counted);
        let head = input.fill_buf().map_err(|e| io_error(&e))?;
        let encoding = if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(b"<\0") {
            Some(Utf16::Little)
        } else if head.starts_with(&[0xFE, 0xFF]) || head.starts_with(b"\0<") {
            Some(Utf16::Big)
        } else {
            None
        };
        let utf8_bom = head.starts_with(&[0xEF, 0xBB, 0xBF]);
        let source: Box<dyn BufRead + '_> = match encoding {
            Some(order) => {
                let mut bytes = Vec::new();
                input.read_to_end(&mut bytes).map_err(|e| io_error(&e))?;
                Box::new(Cursor::new(utf16_to_utf8(&bytes, order).into_bytes()))
            }
            None => {
                if utf8_bom {
                    input.consume(3);
                }
                Box::new(input)
            }
        };
        Ok(Walker::new(source, limits, text_used))
    }

    /// The relationships of a part. A part without a relationships file has none. `part`
    /// is "" for the package itself.
    pub fn relationships(&mut self, part: &str) -> Result<Vec<Relationship>> {
        let path = rels_path(part);
        if !self.has(&path) {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        let mut walker = self.xml(&path)?;
        while let Some(event) = walker.next()? {
            if let Event::Start(el) = event
                && el.name.local == "Relationship"
            {
                let id = el.attr("Id", NO_NS).unwrap_or_default().to_string();
                let kind = el.attr("Type", NO_NS).unwrap_or_default().to_string();
                let external = el.attr("TargetMode", NO_NS) == Some("External");
                let target = match el.attr("Target", NO_NS) {
                    Some(target) if !external => {
                        Some(resolve(dir_of(part), target).ok_or(OfficeError::Damaged)?)
                    }
                    _ => None,
                };
                found.push(Relationship { id, kind, target });
            }
        }
        Ok(found)
    }

    /// The part of the first relationship whose type ends with `suffix`, if any.
    pub fn related(&mut self, part: &str, suffix: &str) -> Result<Option<String>> {
        Ok(self
            .relationships(part)?
            .into_iter()
            .find(|r| r.kind.ends_with(suffix))
            .and_then(|r| r.target))
    }

    /// The main part of the document, found from the package relationships.
    pub fn main_part(&mut self, suffix: &str) -> Result<String> {
        self.related("", suffix)?.ok_or(OfficeError::Damaged)
    }
}

#[derive(Clone, Copy)]
enum Utf16 {
    Little,
    Big,
}

fn utf16_to_utf8(bytes: &[u8], order: Utf16) -> String {
    let body = match bytes {
        [0xFF, 0xFE, rest @ ..] | [0xFE, 0xFF, rest @ ..] => rest,
        _ => bytes,
    };
    let (pairs, _) = body.as_chunks::<2>();
    let units: Vec<u16> = pairs
        .iter()
        .map(|&pair| match order {
            Utf16::Little => u16::from_le_bytes(pair),
            Utf16::Big => u16::from_be_bytes(pair),
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// The relationships file of a part, e.g. `ppt/_rels/presentation.xml.rels`.
fn rels_path(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None if part.is_empty() => "_rels/.rels".to_string(),
        None => format!("_rels/{part}.rels"),
    }
}

/// The folder of a part, "" for the package root.
fn dir_of(part: &str) -> &str {
    part.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Joins a target to the folder of the part that names it. `..` may not leave the package.
fn resolve(base: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        base.split('/').filter(|s| !s.is_empty()).collect()
    };
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// Shared rules for the readers: what is left out of a document. Deleted text, field codes
/// and the fallback of a compatibility choice are never read; the first choice of a
/// compatibility block is read, so a text box is not read twice.
pub(crate) struct Filter {
    depth: usize,
    /// The depth of the element whose subtree is being left out.
    skip_at: Option<usize>,
    /// One flag per open compatibility block: whether its choice was taken.
    choices: Vec<bool>,
}

impl Filter {
    pub fn new() -> Self {
        Self {
            depth: 0,
            skip_at: None,
            choices: Vec::new(),
        }
    }

    pub fn skipping(&self) -> bool {
        self.skip_at.is_some()
    }

    /// Called for each start element. Returns true if it is left out.
    pub fn start(&mut self, name: &Name) -> bool {
        self.depth += 1;
        if self.skip_at.is_some() {
            return true;
        }
        let leave_out = if name.is("AlternateContent", MC_NS) {
            self.choices.push(false);
            false
        } else if name.is("Choice", MC_NS) {
            match self.choices.last_mut() {
                Some(taken) if !*taken => {
                    *taken = true;
                    false
                }
                _ => true,
            }
        } else {
            name.is("Fallback", MC_NS)
                || name.is("del", W_NS)
                || name.is("moveFrom", W_NS)
                || name.is("delText", W_NS)
                || name.is("instrText", W_NS)
        };
        if leave_out {
            self.skip_at = Some(self.depth);
        }
        leave_out
    }

    /// Leaves out the subtree of the element that was just started.
    pub fn skip_current(&mut self) {
        self.skip_at = Some(self.depth);
    }

    /// Called for each end element. Returns true if it belonged to a left-out subtree.
    pub fn end(&mut self, name: &Name) -> bool {
        let skipped = self.skip_at.is_some();
        if self.skip_at == Some(self.depth) {
            self.skip_at = None;
        } else if !skipped && name.is("AlternateContent", MC_NS) {
            self.choices.pop();
        }
        self.depth = self.depth.saturating_sub(1);
        skipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_targets_resolve_inside_the_package() {
        assert_eq!(
            resolve("ppt", "slides/slide1.xml").as_deref(),
            Some("ppt/slides/slide1.xml")
        );
        assert_eq!(
            resolve("ppt/slides", "../notesSlides/n.xml").as_deref(),
            Some("ppt/notesSlides/n.xml")
        );
        assert_eq!(
            resolve("ppt", "/word/document.xml").as_deref(),
            Some("word/document.xml")
        );
        assert_eq!(resolve("ppt", "./a/./b").as_deref(), Some("ppt/a/b"));
        assert_eq!(resolve("", "../../etc/passwd"), None);
        assert_eq!(resolve("ppt", "../../x"), None);
    }

    #[test]
    fn rels_files_are_found_next_to_their_part() {
        assert_eq!(rels_path(""), "_rels/.rels");
        assert_eq!(
            rels_path("ppt/presentation.xml"),
            "ppt/_rels/presentation.xml.rels"
        );
        assert_eq!(rels_path("document.xml"), "_rels/document.xml.rels");
    }

    #[test]
    fn utf16_with_and_without_bom() {
        let text = "<a>é</a>";
        let le: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut with_bom = vec![0xFF, 0xFE];
        with_bom.extend(&le);
        assert_eq!(utf16_to_utf8(&with_bom, Utf16::Little), text);
        let mut be_bom = vec![0xFE, 0xFF];
        be_bom.extend(&be);
        assert_eq!(utf16_to_utf8(&be_bom, Utf16::Big), text);
        assert_eq!(utf16_to_utf8(&le, Utf16::Little), text);
    }
}

/// Builds the zip archives that the tests read. Only invented text is used.
#[cfg(test)]
pub(crate) mod test_support {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    pub fn zip_bytes(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in parts {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    /// A package whose main part is `target`, found from the root relationships.
    pub fn root_rels(target: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="{target}"/></Relationships>"#
        )
    }

    /// A relationships part with the given (id, type suffix, target) entries.
    pub fn rels(entries: &[(&str, &str, &str)]) -> String {
        let items: String = entries
            .iter()
            .map(|(id, kind, target)| {
                format!(
                    r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}" Target="{target}"/>"#
                )
            })
            .collect();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{items}</Relationships>"#
        )
    }

    /// A DOCX with the given body (paragraphs and tables) and any extra parts.
    pub fn docx(body: &str, extra: &[(&str, String)]) -> Vec<u8> {
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>{body}</w:body></w:document>"#
        );
        let mut parts: Vec<(&str, Vec<u8>)> = vec![
            ("_rels/.rels", root_rels("word/document.xml").into_bytes()),
            ("word/document.xml", document.into_bytes()),
        ];
        for (name, text) in extra {
            parts.push((name, text.clone().into_bytes()));
        }
        let refs: Vec<(&str, &[u8])> = parts.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        zip_bytes(&refs)
    }

    /// A paragraph with one run of text, and an optional style id.
    pub fn para(style: Option<&str>, text: &str) -> String {
        let props = match style {
            Some(id) => format!(r#"<w:pPr><w:pStyle w:val="{id}"/></w:pPr>"#),
            None => String::new(),
        };
        format!(r#"<w:p>{props}<w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#)
    }
}
