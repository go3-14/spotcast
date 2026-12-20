//! The text of a PowerPoint presentation, one section per slide, with its speaker notes.
//! Slides are numbered in the order of the presentation, not by their file names. Charts,
//! SmartArt and pictures have no text here. See "Documents" in `docs/ENGINE.md`.

use std::io::{Read, Seek};

use super::{
    A_NS, Element, Event, Filter, Limits, NO_NS, Name, OfficeError, P_NS, Package, R_NS, Result,
};
use crate::text::{Section, document_sections};

/// Reads a presentation into sections, one per slide. Hidden slides are included, because
/// PowerPoint numbers them too.
pub fn read<R: Read + Seek + 'static>(input: R, limits: &Limits) -> Result<Vec<Section>> {
    let mut pkg = Package::open(input, *limits)?;
    let main = pkg.main_part("/officeDocument")?;
    let (first, slide_ids) = slide_list(&mut pkg, &main)?;
    let rels = pkg.relationships(&main)?;
    let mut out = Vec::new();
    for (index, id) in slide_ids.iter().enumerate() {
        let number = first.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
        let slide = rels
            .iter()
            .find(|r| &r.id == id)
            .and_then(|r| r.target.clone())
            .ok_or(OfficeError::Damaged)?;
        let slide_text = read_shapes(&mut pkg, &slide, false)?;
        let notes = match pkg.related(&slide, "/notesSlide")? {
            Some(part) if pkg.has(&part) => read_shapes(&mut pkg, &part, true)?.body,
            _ => String::new(),
        };
        let mut text = String::new();
        if !slide_text.title.is_empty() {
            text.push_str(&slide_text.title);
            text.push('\n');
        }
        text.push_str(&slide_text.body);
        if !notes.trim().is_empty() {
            // The notes come after a blank line.
            text.push('\n');
            text.push_str(&notes);
        }
        let title = (!slide_text.title.is_empty()).then_some(slide_text.title.as_str());
        out.extend(document_sections(Some(number), title, &text));
    }
    Ok(out)
}

/// The first slide number and the relationship ids of the slides, in presentation order.
fn slide_list<R: Read + Seek + 'static>(
    pkg: &mut Package<R>,
    main: &str,
) -> Result<(u32, Vec<String>)> {
    let mut first = 1;
    let mut ids = Vec::new();
    let mut walker = pkg.xml(main)?;
    while let Some(event) = walker.next()? {
        if let Event::Start(el) = event {
            if el.name.is("presentation", P_NS) {
                first = el
                    .attr("firstSlideNum", NO_NS)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
            } else if el.name.is("sldId", P_NS)
                && let Some(id) = el.attr("id", R_NS)
            {
                ids.push(id.to_string());
            }
        }
    }
    Ok((first, ids))
}

/// The text of a slide or of its notes. `title` is empty when there is no title.
struct Text {
    title: String,
    body: String,
}

/// Where the text of the current shape goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Body,
    Title,
    /// Slide numbers, dates, headers and footers: not the text of the slide.
    Skip,
}

#[derive(Debug, Default)]
struct Table {
    rows: Vec<String>,
    cells: Vec<String>,
    cell: Option<String>,
}

/// Builds the text of one slide or notes page from its events.
struct Shapes {
    notes: bool,
    /// The shape that is open, if any. Its placeholder type is read from its `p:ph`.
    kind: Option<Kind>,
    para: Option<String>,
    open_text: u32,
    tables: Vec<Table>,
    title: String,
    body: String,
}

impl Shapes {
    fn new(notes: bool) -> Self {
        Self {
            notes,
            kind: None,
            para: None,
            open_text: 0,
            tables: Vec::new(),
            title: String::new(),
            body: String::new(),
        }
    }

    fn placeholder(&self, ty: &str) -> Kind {
        if self.notes {
            // Only the notes text. The slide image, slide number and so on are left out.
            if ty == "body" { Kind::Body } else { Kind::Skip }
        } else {
            match ty {
                "title" | "ctrTitle" => Kind::Title,
                "sldNum" | "dt" | "ftr" | "hdr" => Kind::Skip,
                _ => Kind::Body,
            }
        }
    }

    fn start(&mut self, el: &Element) {
        let name = &el.name;
        if name.is("sp", P_NS) {
            self.kind = Some(if self.notes { Kind::Skip } else { Kind::Body });
        } else if name.is("ph", P_NS) {
            let ty = el.attr("type", NO_NS).unwrap_or("obj");
            if self.kind.is_some() {
                self.kind = Some(self.placeholder(ty));
            }
        } else if name.is("p", A_NS) {
            self.para = Some(String::new());
        } else if name.is("t", A_NS) {
            self.open_text += 1;
        } else if name.is("br", A_NS) {
            if let Some(para) = self.para.as_mut() {
                para.push('\n');
            }
        } else if name.is("tbl", A_NS) {
            self.tables.push(Table::default());
        } else if name.is("tc", A_NS)
            && let Some(table) = self.tables.last_mut()
        {
            table.cell = Some(String::new());
        }
    }

    fn end(&mut self, name: &Name) {
        if name.is("t", A_NS) {
            self.open_text = self.open_text.saturating_sub(1);
        } else if name.is("p", A_NS) {
            if let Some(para) = self.para.take() {
                self.emit(&para, " ");
            }
        } else if name.is("sp", P_NS) {
            self.kind = None;
        } else if name.is("tc", A_NS) {
            if let Some(table) = self.tables.last_mut() {
                let cell = table.cell.take().unwrap_or_default();
                table.cells.push(cell);
            }
        } else if name.is("tr", A_NS) {
            if let Some(table) = self.tables.last_mut() {
                let row = table.cells.join("\t");
                table.rows.push(row);
                table.cells.clear();
            }
        } else if name.is("tbl", A_NS)
            && let Some(table) = self.tables.pop()
        {
            let lines = table.rows.join("\n");
            self.emit(&lines, "\n");
        }
    }

    fn text(&mut self, text: &str) {
        if self.open_text > 0
            && let Some(para) = self.para.as_mut()
        {
            para.push_str(text);
        }
    }

    /// Adds a paragraph, or a table's lines, to the cell being filled or to its shape.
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
        match self
            .kind
            .unwrap_or(if self.notes { Kind::Skip } else { Kind::Body })
        {
            Kind::Title => {
                if !self.title.is_empty() {
                    self.title.push(' ');
                }
                self.title.push_str(text);
            }
            Kind::Body => {
                self.body.push_str(text);
                self.body.push('\n');
            }
            Kind::Skip => {}
        }
    }
}

fn read_shapes<R: Read + Seek + 'static>(
    pkg: &mut Package<R>,
    part: &str,
    notes: bool,
) -> Result<Text> {
    let mut walker = pkg.xml(part)?;
    let mut filter = Filter::new();
    let mut shapes = Shapes::new(notes);
    while let Some(event) = walker.next()? {
        match event {
            Event::Start(el) => {
                if !filter.start(&el.name) {
                    shapes.start(&el);
                }
            }
            Event::End(name) => {
                if !filter.end(&name) {
                    shapes.end(&name);
                }
            }
            Event::Text(text) => {
                if !filter.skipping() {
                    shapes.text(&text);
                }
            }
        }
    }
    Ok(Text {
        title: shapes.title,
        body: shapes.body,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::office::test_support::{rels, root_rels, zip_bytes};

    const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006""#;

    fn slide(shapes: &str, hidden: bool) -> String {
        let show = if hidden { r#" show="0""# } else { "" };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><p:sld {NS}{show}><p:cSld><p:spTree>{shapes}</p:spTree></p:cSld></p:sld>"#
        )
    }

    /// A shape with a placeholder type (or none) and one paragraph per text.
    fn shape(ph: Option<&str>, paras: &[&str]) -> String {
        let ph = ph.map_or(String::new(), |ty| format!(r#"<p:ph type="{ty}"/>"#));
        let paras: String = paras
            .iter()
            .map(|t| format!(r#"<a:p><a:r><a:t>{t}</a:t></a:r></a:p>"#))
            .collect();
        format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="s"/><p:cNvSpPr/><p:nvPr>{ph}</p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{paras}</p:txBody></p:sp>"#
        )
    }

    fn table(rows: &[&[&str]]) -> String {
        let rows: String = rows
            .iter()
            .map(|cells| {
                let cells: String = cells
                    .iter()
                    .map(|t| {
                        format!(
                            r#"<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{t}</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc>"#
                        )
                    })
                    .collect();
                format!("<a:tr>{cells}</a:tr>")
            })
            .collect();
        format!(
            r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="t"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm/><a:graphic><a:graphicData><a:tbl><a:tblGrid/>{rows}</a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#
        )
    }

    fn group(inner: &str) -> String {
        format!(
            r#"<p:grpSp><p:nvGrpSpPr><p:cNvPr id="4" name="g"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{inner}</p:grpSp>"#
        )
    }

    fn notes(body: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><p:notes {NS}><p:cSld><p:spTree>{}{}{}</p:spTree></p:cSld></p:notes>"#,
            shape(Some("sldImg"), &[]),
            shape(Some("body"), &[body]),
            shape(Some("sldNum"), &["99"]),
        )
    }

    /// A deck whose files are not in presentation order. Slide 2 is shown first, from
    /// number 5, and the third slide is hidden.
    fn deck() -> Vec<u8> {
        let presentation = format!(
            r#"<?xml version="1.0"?><p:presentation {NS} firstSlideNum="5"><p:sldIdLst><p:sldId id="256" r:id="rId3"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="rId4"/></p:sldIdLst></p:presentation>"#
        );
        let pres_rels = rels(&[
            ("rId2", "slide", "slides/slide1.xml"),
            ("rId3", "slide", "slides/slide2.xml"),
            ("rId4", "slide", "slides/slide3.xml"),
        ]);
        let slide2 = slide(
            &[
                shape(Some("ctrTitle"), &["Results"]),
                shape(None, &["Key point one", "Wo</a:t></a:r><a:r><a:t>rd"]),
                shape(Some("sldNum"), &["5"]),
                table(&[&["Alpha", "Beta"], &["Gamma", "Delta"]]),
                group(&shape(None, &["Grouped text"])),
            ]
            .concat(),
            false,
        );
        let slide1 = slide(
            &[
                shape(Some("title"), &["Budget"]),
                format!(
                    "<mc:AlternateContent><mc:Choice Requires=\"a14\">{}</mc:Choice><mc:Fallback>{}</mc:Fallback></mc:AlternateContent>",
                    shape(None, &["CHOICE"]),
                    shape(None, &["FALLBACK"]),
                ),
            ]
            .concat(),
            false,
        );
        let slide3 = slide(&shape(Some("title"), &["Hidden one"]), true);
        let slide2_rels = rels(&[("rId1", "notesSlide", "../notesSlides/notesSlide1.xml")]);
        let presentation_rels_root = root_rels("ppt/presentation.xml");
        let notes1 = notes("Speaker note text");
        zip_bytes(&[
            ("_rels/.rels", presentation_rels_root.as_bytes()),
            ("ppt/presentation.xml", presentation.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
            ("ppt/slides/slide1.xml", slide1.as_bytes()),
            ("ppt/slides/slide2.xml", slide2.as_bytes()),
            ("ppt/slides/slide3.xml", slide3.as_bytes()),
            ("ppt/slides/_rels/slide2.xml.rels", slide2_rels.as_bytes()),
            ("ppt/notesSlides/notesSlide1.xml", notes1.as_bytes()),
        ])
    }

    fn read_deck(bytes: Vec<u8>) -> Result<Vec<Section>> {
        read(Cursor::new(bytes), &Limits::DEFAULT)
    }

    #[test]
    fn slides_are_numbered_in_presentation_order_from_the_first_number() {
        let sections = read_deck(deck()).unwrap();
        let numbers: Vec<Option<u32>> = sections.iter().map(|s| s.page).collect();
        assert_eq!(numbers.len(), 3);
        assert_eq!(numbers, vec![Some(5), Some(6), Some(7)]);
        assert_eq!(sections[0].heading.as_deref(), Some("Results"));
        assert_eq!(sections[1].heading.as_deref(), Some("Budget"));
        // A hidden slide is still a slide.
        assert_eq!(sections[2].heading.as_deref(), Some("Hidden one"));
    }

    #[test]
    fn text_has_lines_tables_groups_split_runs_and_notes_after_a_blank_line() {
        let sections = read_deck(deck()).unwrap();
        assert_eq!(
            sections[0].text,
            "Results\nKey point one\nWord\nAlpha\tBeta\nGamma\tDelta\nGrouped text\n\nSpeaker note text\n"
        );
    }

    #[test]
    fn slide_numbers_in_notes_and_on_slides_are_not_text() {
        let text: String = read_deck(deck())
            .unwrap()
            .iter()
            .map(|s| s.text.clone())
            .collect();
        assert!(!text.contains("99"));
        assert!(!text.contains("\n5\n"));
    }

    #[test]
    fn a_compatibility_choice_is_read_once() {
        let text: String = read_deck(deck())
            .unwrap()
            .iter()
            .map(|s| s.text.clone())
            .collect();
        assert!(text.contains("CHOICE"));
        assert!(!text.contains("FALLBACK"));
    }

    #[test]
    fn a_slide_listed_but_missing_is_damaged() {
        let presentation = format!(
            r#"<?xml version="1.0"?><p:presentation {NS}><p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst></p:presentation>"#
        );
        let pres_rels = rels(&[("rId2", "slide", "slides/gone.xml")]);
        let root = root_rels("ppt/presentation.xml");
        let bytes = zip_bytes(&[
            ("_rels/.rels", root.as_bytes()),
            ("ppt/presentation.xml", presentation.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
        ]);
        assert!(matches!(read_deck(bytes), Err(OfficeError::Damaged)));
    }
}
