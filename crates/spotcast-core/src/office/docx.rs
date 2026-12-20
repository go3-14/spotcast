//! The text of a Word document. A new section starts at each heading paragraph, so a hit
//! can say which heading it is under. See "Documents" in `docs/ENGINE.md`.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek};

use super::{Element, Event, Filter, Limits, Name, Package, Result, W_NS};
use crate::text::{Section, document_sections};

/// A part of the text: its heading, if any, and its lines.
type Part = (Option<String>, String);

/// Reads a DOCX file into sections. Footnotes and endnotes come last, under their own
/// headings. Comments, headers and footers are left out.
pub fn read<R: Read + Seek + 'static>(input: R, limits: &Limits) -> Result<Vec<Section>> {
    let mut pkg = Package::open(input, *limits)?;
    let main = pkg.main_part("/officeDocument")?;
    let styles = load_styles(&mut pkg, &main)?;
    let mut out = Vec::new();
    for (heading, text) in read_body(&mut pkg, &main, &styles, true)? {
        out.extend(document_sections(None, heading.as_deref(), &text));
    }
    for (suffix, title) in [("/footnotes", "Footnotes"), ("/endnotes", "Endnotes")] {
        let Some(part) = pkg.related(&main, suffix)? else {
            continue;
        };
        if !pkg.has(&part) {
            continue;
        }
        let text: String = read_body(&mut pkg, &part, &styles, false)?
            .into_iter()
            .map(|(_, text)| text)
            .collect();
        out.extend(document_sections(None, Some(title), &text));
    }
    Ok(out)
}

#[derive(Debug, Default)]
struct Style {
    name: Option<String>,
    based_on: Option<String>,
    outline: Option<u8>,
}

/// The styles of the document, by style id.
#[derive(Debug, Default)]
struct Styles(HashMap<String, Style>);

impl Styles {
    /// A style is a heading if its outline level is 0 to 5, or its name is "Title" or
    /// "heading 1" to "heading 6". The names are English in every language. The style it is
    /// based on counts too, unless it sets an outline level itself. A loop stops the walk.
    fn is_heading(&self, id: &str) -> bool {
        let mut current = Some(id.to_string());
        let mut seen = HashSet::new();
        while let Some(id) = current.take() {
            if !seen.insert(id.clone()) {
                break;
            }
            let Some(style) = self.0.get(&id) else {
                break;
            };
            if let Some(level) = style.outline {
                return level <= 5;
            }
            if style.name.as_deref().is_some_and(is_heading_name) {
                return true;
            }
            current = style.based_on.clone();
        }
        false
    }
}

fn is_heading_name(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    if name == "title" {
        return true;
    }
    name.strip_prefix("heading ")
        .and_then(|n| n.trim().parse::<u8>().ok())
        .is_some_and(|n| (1..=6).contains(&n))
}

fn load_styles<R: Read + Seek + 'static>(pkg: &mut Package<R>, main: &str) -> Result<Styles> {
    let Some(part) = pkg.related(main, "/styles")? else {
        return Ok(Styles::default());
    };
    if !pkg.has(&part) {
        return Ok(Styles::default());
    }
    let mut styles = HashMap::new();
    let mut current: Option<(String, Style)> = None;
    let mut walker = pkg.xml(&part)?;
    while let Some(event) = walker.next()? {
        match event {
            Event::Start(el) => {
                if el.name.is("style", W_NS) {
                    current = el
                        .attr("styleId", W_NS)
                        .map(|id| (id.to_string(), Style::default()));
                } else if let Some((_, style)) = current.as_mut() {
                    if el.name.is("name", W_NS) {
                        style.name = el.attr("val", W_NS).map(str::to_string);
                    } else if el.name.is("basedOn", W_NS) {
                        style.based_on = el.attr("val", W_NS).map(str::to_string);
                    } else if el.name.is("outlineLvl", W_NS) {
                        style.outline = el.attr("val", W_NS).and_then(|v| v.parse().ok());
                    }
                }
            }
            Event::End(name) => {
                if name.is("style", W_NS)
                    && let Some((id, style)) = current.take()
                {
                    styles.insert(id, style);
                }
            }
            Event::Text(_) => {}
        }
    }
    Ok(Styles(styles))
}

/// A paragraph that is still open. Paragraphs can nest: a text box is a paragraph in a run.
#[derive(Debug, Default)]
struct Para {
    text: String,
    style: Option<String>,
    outline: Option<u8>,
}

/// A table that is still open. Its rows are kept as lines of cells joined by tabs.
#[derive(Debug, Default)]
struct Table {
    rows: Vec<String>,
    cells: Vec<String>,
    cell: Option<String>,
}

/// Builds the sections of one part from its events.
struct Body<'s> {
    styles: &'s Styles,
    headings: bool,
    done: Vec<Part>,
    heading: Option<String>,
    text: String,
    paras: Vec<Para>,
    tables: Vec<Table>,
    /// How many `w:t` elements are open.
    open_text: u32,
    /// How many property elements are open. Their tabs are tab stops, not tabs.
    properties: u32,
}

impl<'s> Body<'s> {
    fn new(styles: &'s Styles, headings: bool) -> Self {
        Self {
            styles,
            headings,
            done: Vec::new(),
            heading: None,
            text: String::new(),
            paras: Vec::new(),
            tables: Vec::new(),
            open_text: 0,
            properties: 0,
        }
    }

    fn start(&mut self, el: &Element) {
        let name = &el.name;
        if name.is("p", W_NS) {
            self.paras.push(Para::default());
        } else if name.is("t", W_NS) {
            self.open_text += 1;
        } else if name.is("pStyle", W_NS) {
            if let Some(para) = self.paras.last_mut() {
                para.style = el.attr("val", W_NS).map(str::to_string);
            }
        } else if name.is("outlineLvl", W_NS) {
            if let Some(para) = self.paras.last_mut() {
                para.outline = el.attr("val", W_NS).and_then(|v| v.parse().ok());
            }
        } else if is_property(name) {
            self.properties += 1;
        } else if self.properties == 0 {
            if name.is("tab", W_NS) {
                self.push("\t");
            } else if name.is("br", W_NS) || name.is("cr", W_NS) {
                self.push("\n");
            } else if name.is("noBreakHyphen", W_NS) {
                self.push("-");
            } else if name.is("tbl", W_NS) {
                self.tables.push(Table::default());
            } else if name.is("tc", W_NS)
                && let Some(table) = self.tables.last_mut()
            {
                table.cell = Some(String::new());
            }
        }
        // softHyphen gives nothing, and other elements only contain text or more elements.
    }

    fn end(&mut self, name: &Name) {
        if name.is("t", W_NS) {
            self.open_text = self.open_text.saturating_sub(1);
        } else if is_property(name) {
            self.properties = self.properties.saturating_sub(1);
        } else if name.is("p", W_NS) {
            if let Some(para) = self.paras.pop() {
                self.finish_paragraph(para);
            }
        } else if name.is("tc", W_NS) {
            if let Some(table) = self.tables.last_mut() {
                let cell = table.cell.take().unwrap_or_default();
                table.cells.push(cell);
            }
        } else if name.is("tr", W_NS) {
            if let Some(table) = self.tables.last_mut() {
                let row = table.cells.join("\t");
                table.rows.push(row);
                table.cells.clear();
            }
        } else if name.is("tbl", W_NS)
            && let Some(table) = self.tables.pop()
        {
            let lines = table.rows.join("\n");
            self.emit(&lines, "\n");
        }
    }

    fn text(&mut self, text: &str) {
        if self.open_text > 0 {
            self.push(text);
        }
    }

    fn push(&mut self, text: &str) {
        if let Some(para) = self.paras.last_mut() {
            para.text.push_str(text);
        }
    }

    fn finish_paragraph(&mut self, para: Para) {
        if self.headings
            && self.paras.is_empty()
            && self.tables.is_empty()
            && self.is_heading(&para)
        {
            let heading = collapse(&para.text);
            self.new_section(if heading.is_empty() {
                None
            } else {
                Some(heading)
            });
        } else {
            self.emit(&para.text, " ");
        }
    }

    fn is_heading(&self, para: &Para) -> bool {
        match para.outline {
            Some(level) => level <= 5,
            None => para
                .style
                .as_deref()
                .is_some_and(|id| self.styles.is_heading(id)),
        }
    }

    /// Adds text to the cell being filled, or to the body. `join` separates it from the
    /// text that is already in the cell.
    fn emit(&mut self, text: &str, join: &str) {
        if text.trim().is_empty() {
            return;
        }
        if let Some(table) = self.tables.last_mut() {
            if let Some(cell) = table.cell.as_mut() {
                if !cell.trim().is_empty() {
                    cell.push_str(join);
                }
                cell.push_str(text);
            }
            return;
        }
        self.text.push_str(text);
        self.text.push('\n');
    }

    fn new_section(&mut self, heading: Option<String>) {
        let text = std::mem::take(&mut self.text);
        let previous = std::mem::replace(&mut self.heading, heading.clone());
        if previous.is_some() || !text.trim().is_empty() {
            self.done.push((previous, text));
        }
        if let Some(heading) = heading {
            self.text.push_str(&heading);
            self.text.push('\n');
        }
    }

    fn finish(mut self) -> Vec<Part> {
        let heading = self.heading.take();
        let text = std::mem::take(&mut self.text);
        if heading.is_some() || !text.trim().is_empty() {
            self.done.push((heading, text));
        }
        self.done
    }
}

/// Elements whose content is properties, not text. Tabs inside them are tab stops.
fn is_property(name: &Name) -> bool {
    ["pPr", "rPr", "tblPr", "sectPr", "tabs"]
        .iter()
        .any(|local| name.is(local, W_NS))
}

/// Footnote and endnote separators are not notes.
fn is_separator(el: &Element) -> bool {
    (el.name.is("footnote", W_NS) || el.name.is("endnote", W_NS))
        && matches!(
            el.attr("type", W_NS),
            Some("separator" | "continuationSeparator" | "continuationNotice")
        )
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn read_body<R: Read + Seek + 'static>(
    pkg: &mut Package<R>,
    part: &str,
    styles: &Styles,
    headings: bool,
) -> Result<Vec<Part>> {
    let mut walker = pkg.xml(part)?;
    let mut filter = Filter::new();
    let mut body = Body::new(styles, headings);
    while let Some(event) = walker.next()? {
        match event {
            Event::Start(el) => {
                if filter.start(&el.name) {
                    continue;
                }
                if is_separator(&el) {
                    filter.skip_current();
                    continue;
                }
                body.start(&el);
            }
            Event::End(name) => {
                if !filter.end(&name) {
                    body.end(&name);
                }
            }
            Event::Text(text) => {
                if !filter.skipping() {
                    body.text(&text);
                }
            }
        }
    }
    Ok(body.finish())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::time::Instant;

    use super::*;
    use crate::office::OfficeError;
    use crate::office::test_support::{docx, para, rels, zip_bytes};

    const STYLES: &str = r#"<?xml version="1.0"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:style w:styleId="Heading1"><w:name w:val="heading 1"/></w:style>
<w:style w:styleId="Titre2"><w:name w:val="heading 2"/></w:style>
<w:style w:styleId="Base"><w:name w:val="Title"/></w:style>
<w:style w:styleId="Derived"><w:basedOn w:val="Base"/></w:style>
<w:style w:styleId="Loop1"><w:basedOn w:val="Loop2"/></w:style>
<w:style w:styleId="Loop2"><w:basedOn w:val="Loop1"/></w:style>
</w:styles>"#;

    fn styles_part() -> (&'static str, String) {
        ("word/styles.xml", STYLES.to_string())
    }

    fn with_styles(body: &str) -> Vec<u8> {
        let doc_rels = rels(&[("rId5", "styles", "styles.xml")]);
        docx(
            body,
            &[("word/_rels/document.xml.rels", doc_rels), styles_part()],
        )
    }

    /// The (heading, text) of every section, for comparing.
    fn pairs(sections: &[Section]) -> Vec<(Option<String>, String)> {
        sections
            .iter()
            .map(|s| (s.heading.clone(), s.text.clone()))
            .collect()
    }

    fn read_ok(bytes: Vec<u8>) -> Vec<Section> {
        read(Cursor::new(bytes), &Limits::DEFAULT).expect("the document should be read")
    }

    fn all_text(sections: &[Section]) -> String {
        sections.iter().map(|s| s.text.as_str()).collect()
    }

    fn pair(heading: Option<&str>, text: &str) -> (Option<String>, String) {
        (heading.map(str::to_string), text.to_string())
    }

    #[test]
    fn headings_by_outline_style_name_translated_id_and_based_on() {
        let body = [
            para(None, "Intro"),
            para(Some("Heading1"), "First"),
            para(None, "body a"),
            para(Some("Titre2"), "Second"),
            para(None, "body b"),
            para(Some("Derived"), "Third"),
            para(Some("Loop1"), "not a heading"),
            r#"<w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Fourth</w:t></w:r></w:p>"#
                .to_string(),
        ]
        .concat();
        let sections = read_ok(with_styles(&body));
        assert_eq!(
            pairs(&sections),
            vec![
                pair(None, "Intro\n"),
                pair(Some("First"), "First\nbody a\n"),
                pair(Some("Second"), "Second\nbody b\n"),
                pair(Some("Third"), "Third\nnot a heading\n"),
                pair(Some("Fourth"), "Fourth\n"),
            ]
        );
    }

    #[test]
    fn split_runs_join_without_spaces_and_breaks_and_tabs_are_kept() {
        let body = concat!(
            "<w:p><w:r><w:t>Hel</w:t></w:r><w:r><w:t>lo</w:t></w:r></w:p>",
            "<w:p><w:r><w:t>a</w:t><w:tab/><w:t>b</w:t></w:r></w:p>",
            "<w:p><w:r><w:t>x</w:t></w:r><w:r><w:br/></w:r><w:r><w:t>y</w:t></w:r></w:p>",
            "<w:p><w:r><w:t>c</w:t><w:noBreakHyphen/><w:t>d</w:t><w:softHyphen/><w:t>e</w:t></w:r></w:p>",
        );
        let text = all_text(&read_ok(docx(body, &[])));
        assert!(text.contains("Hello\n"), "{text:?}");
        assert!(text.contains("a\tb\n"), "{text:?}");
        assert!(text.contains("x\ny\n"), "{text:?}");
        assert!(text.contains("c-de\n"), "{text:?}");
    }

    #[test]
    fn deleted_text_and_field_codes_are_absent_and_inserted_text_is_kept() {
        let body = concat!(
            "<w:p><w:r><w:t xml:space=\"preserve\">keep </w:t></w:r>",
            "<w:del w:id=\"1\" w:author=\"someone\"><w:r><w:delText>GONE</w:delText></w:r></w:del>",
            "<w:ins w:id=\"2\" w:author=\"someone\"><w:r><w:t>NEW</w:t></w:r></w:ins></w:p>",
            "<w:p><w:moveFrom w:id=\"3\"><w:r><w:t>MOVED</w:t></w:r></w:moveFrom></w:p>",
            "<w:p><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:instrText>FIELDCODE</w:instrText></w:r>",
            "<w:r><w:t>shown</w:t></w:r></w:p>",
            "<w:p><w:hyperlink r:id=\"rId9\"><w:r><w:t>link text</w:t></w:r></w:hyperlink></w:p>",
        );
        let text = all_text(&read_ok(docx(body, &[])));
        assert!(text.contains("keep NEW"), "{text:?}");
        assert!(!text.contains("GONE"));
        assert!(!text.contains("MOVED"));
        assert!(!text.contains("FIELDCODE"));
        assert!(text.contains("shown"));
        assert!(text.contains("link text"));
    }

    #[test]
    fn tables_join_cells_with_tabs_and_nested_tables_are_read() {
        let body = concat!(
            "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>A1</w:t></w:r></w:p></w:tc>",
            "<w:tc><w:p><w:r><w:t>B1</w:t></w:r></w:p></w:tc></w:tr>",
            "<w:tr><w:tc><w:p><w:r><w:t>A2</w:t></w:r></w:p>",
            "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>N1</w:t></w:r></w:p></w:tc>",
            "<w:tc><w:p><w:r><w:t>N2</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:tc>",
            "<w:tc><w:p><w:r><w:t>B2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>",
        );
        let text = all_text(&read_ok(docx(body, &[])));
        assert!(text.contains("A1\tB1\n"), "{text:?}");
        assert!(text.contains("N1\tN2\tB2"), "{text:?}");
    }

    #[test]
    fn alternate_content_is_read_once_from_the_choice() {
        let body = concat!(
            "<w:p><w:r><mc:AlternateContent><mc:Choice Requires=\"wps\"><w:drawing>",
            "<w:t>BOXTEXT</w:t></w:drawing></mc:Choice><mc:Fallback><w:pict>",
            "<w:t>BOXTEXT</w:t></w:pict></mc:Fallback></mc:AlternateContent></w:r></w:p>",
        );
        let text = all_text(&read_ok(docx(body, &[])));
        assert_eq!(text.matches("BOXTEXT").count(), 1, "{text:?}");
    }

    #[test]
    fn utf16_strict_namespace_and_character_references() {
        let styles = r#"<?xml version="1.0"?><w:styles xmlns:w="http://purl.oclc.org/ooxml/wordprocessingml/main">
<w:style w:styleId="Heading1"><w:name w:val="heading 1"/></w:style></w:styles>"#;
        let document = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>",
            "<w:document xmlns:w=\"http://purl.oclc.org/ooxml/wordprocessingml/main\"><w:body>",
            "<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t>Caf&#233; &amp; cr&#xE8;me</w:t></w:r></w:p>",
            "<w:p><w:r><w:t>body</w:t></w:r></w:p>",
            "</w:body></w:document>",
        );
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(document.encode_utf16().flat_map(u16::to_le_bytes));
        let doc_rels = rels(&[("rId5", "styles", "styles.xml")]);
        let bytes = zip_bytes(&[
            ("_rels/.rels", root_rels_doc().as_bytes()),
            ("word/document.xml", &utf16),
            ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
            ("word/styles.xml", styles.as_bytes()),
        ]);
        let sections = read_ok(bytes);
        assert_eq!(
            pairs(&sections),
            vec![pair(Some("Café & crème"), "Café & crème\nbody\n")]
        );
    }

    fn root_rels_doc() -> String {
        crate::office::test_support::root_rels("word/document.xml")
    }

    #[test]
    fn footnotes_come_last_and_separators_are_left_out() {
        let footnotes = r#"<?xml version="1.0"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:t>SEPARATOR</w:t></w:r></w:p></w:footnote>
<w:footnote w:id="1"><w:p><w:r><w:t>NOTE ONE</w:t></w:r></w:p></w:footnote></w:footnotes>"#;
        let doc_rels = rels(&[("rId7", "footnotes", "footnotes.xml")]);
        let bytes = docx(
            &para(None, "Main text"),
            &[
                ("word/_rels/document.xml.rels", doc_rels),
                ("word/footnotes.xml", footnotes.to_string()),
            ],
        );
        let sections = read_ok(bytes);
        assert_eq!(
            pairs(&sections),
            vec![
                pair(None, "Main text\n"),
                pair(Some("Footnotes"), "NOTE ONE\n"),
            ]
        );
    }

    #[test]
    fn a_text_file_named_docx_and_truncated_files_are_damaged() {
        let text = read(
            Cursor::new(b"plain words, not a zip".to_vec()),
            &Limits::DEFAULT,
        );
        assert!(matches!(text, Err(OfficeError::Damaged)));
        let whole = docx(&para(None, "hello"), &[]);
        let cut = read(
            Cursor::new(whole[..whole.len() / 2].to_vec()),
            &Limits::DEFAULT,
        );
        assert!(matches!(cut, Err(OfficeError::Damaged)));
    }

    #[test]
    fn encrypted_containers_are_protected() {
        let mut ole = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        ole.extend(vec![0u8; 512]);
        let result = read(Cursor::new(ole), &Limits::DEFAULT);
        assert!(matches!(result, Err(OfficeError::Protected)));
    }

    #[test]
    fn a_missing_main_part_and_broken_xml_are_damaged() {
        let no_main = zip_bytes(&[("_rels/.rels", root_rels_doc().as_bytes())]);
        assert!(matches!(
            read(Cursor::new(no_main), &Limits::DEFAULT),
            Err(OfficeError::Damaged)
        ));
        let broken = docx("<w:p><w:r><w:t>x</w:r></w:p>", &[]);
        assert!(matches!(
            read(Cursor::new(broken), &Limits::DEFAULT),
            Err(OfficeError::Damaged)
        ));
    }

    #[test]
    fn deep_nesting_and_entities_from_a_dtd_are_refused() {
        let deep = format!(
            "{}{}",
            "<w:sdt><w:sdtContent>".repeat(300),
            "</w:sdtContent></w:sdt>".repeat(300)
        );
        assert!(matches!(
            read(Cursor::new(docx(&deep, &[])), &Limits::DEFAULT),
            Err(OfficeError::Damaged)
        ));
        let laughs = concat!(
            "<!DOCTYPE w:document [<!ENTITY lol \"lol\"><!ENTITY lol2 \"&lol;&lol;&lol;\">]>",
            "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">",
            "<w:body><w:p><w:r><w:t>&lol2;</w:t></w:r></w:p></w:body></w:document>",
        );
        let bytes = zip_bytes(&[
            ("_rels/.rels", root_rels_doc().as_bytes()),
            ("word/document.xml", laughs.as_bytes()),
        ]);
        assert!(matches!(
            read(Cursor::new(bytes), &Limits::DEFAULT),
            Err(OfficeError::Damaged)
        ));
    }

    #[test]
    fn each_limit_refuses_the_document() {
        let body = para(None, &"word ".repeat(100));
        let bytes = docx(&body, &[]);
        let small = |change: fn(&mut Limits)| {
            let mut limits = Limits::DEFAULT;
            change(&mut limits);
            read(Cursor::new(bytes.clone()), &limits)
        };
        assert!(matches!(
            small(|l| l.max_entries = 1),
            Err(OfficeError::TooLarge)
        ));
        assert!(matches!(
            small(|l| l.max_part_bytes = 100),
            Err(OfficeError::TooLarge)
        ));
        assert!(matches!(
            small(|l| l.max_total_bytes = 300),
            Err(OfficeError::TooLarge)
        ));
        assert!(matches!(
            small(|l| l.max_text_bytes = 50),
            Err(OfficeError::TooLarge)
        ));
        assert!(matches!(
            small(|l| l.max_depth = 2),
            Err(OfficeError::Damaged)
        ));
        assert!(small(|_| {}).is_ok());
    }

    #[test]
    fn header_sizes_that_lie_do_not_stop_the_count() {
        // The archive says the document is 1 byte long, but it is 40 MiB when it is read.
        let spaces = " ".repeat(40 * 1024 * 1024);
        let document = format!(
            "<?xml version=\"1.0\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p><w:r><w:t>{spaces}</w:t></w:r></w:p></w:body></w:document>"
        );
        let mut bytes = zip_bytes(&[
            (
                "_rels/.rels",
                crate::office::test_support::root_rels("word/document.xml").as_bytes(),
            ),
            ("word/document.xml", document.as_bytes()),
        ]);
        // The uncompressed size is written twice, in the local and the central header.
        let real = (document.len() as u32).to_le_bytes();
        let lie = 1u32.to_le_bytes();
        let mut patched = 0;
        let mut i = 0;
        while i + 4 <= bytes.len() {
            if bytes[i..i + 4] == real {
                bytes[i..i + 4].copy_from_slice(&lie);
                patched += 1;
                i += 4;
            } else {
                i += 1;
            }
        }
        assert!(patched >= 1);
        let result = read(Cursor::new(bytes), &Limits::DEFAULT);
        assert!(
            matches!(
                result,
                Err(OfficeError::TooLarge) | Err(OfficeError::Damaged)
            ),
            "{result:?}"
        );
    }

    #[test]
    fn a_zip_bomb_is_refused_quickly() {
        // 40 MiB of spaces are a few tens of kilobytes in the archive.
        let spaces = " ".repeat(40 * 1024 * 1024);
        let document = format!(
            "<?xml version=\"1.0\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p><w:r><w:t>{spaces}</w:t></w:r></w:p></w:body></w:document>"
        );
        let bytes = zip_bytes(&[
            ("_rels/.rels", root_rels_doc().as_bytes()),
            ("word/document.xml", document.as_bytes()),
        ]);
        assert!(
            bytes.len() < 1024 * 1024,
            "the archive is {} bytes",
            bytes.len()
        );
        let started = Instant::now();
        let result = read(Cursor::new(bytes), &Limits::DEFAULT);
        assert!(matches!(result, Err(OfficeError::TooLarge)), "{result:?}");
        assert!(started.elapsed().as_secs() < 10);
    }
}
