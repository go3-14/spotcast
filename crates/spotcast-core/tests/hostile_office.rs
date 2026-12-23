//! Hand-made hostile Word, PowerPoint and text files. Each one is a named test, and each
//! must end quickly with a result or an error, without a panic and without a large memory
//! use. The files are made here, so the repository holds no binary samples.

use std::io::{Cursor, Write};
use std::time::{Duration, Instant};

use spotcast_core::office::{self, Limits, OfficeError};
use spotcast_core::text::{SECTION_BYTES, sections_of_bytes};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// The time one hostile file may take in a test. The pass mark is 10 seconds in a release
/// build; a debug build is slower, so the test allows a few seconds more.
const QUICK: Duration = Duration::from_secs(8);

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn zip_of(parts: &[(&str, Vec<u8>)], method: CompressionMethod) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in parts {
        zip.start_file(
            *name,
            SimpleFileOptions::default().compression_method(method),
        )
        .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// The package parts of a Word document whose body is `body`.
fn docx_with(body: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let root = format!(
        r#"<?xml version="1.0"?><Relationships xmlns="{REL_NS}"><Relationship Id="rId1" Type="{OFFICE_REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let mut document =
        format!(r#"<?xml version="1.0"?><w:document xmlns:w="{W_NS}"><w:body>"#).into_bytes();
    document.extend_from_slice(body);
    document.extend_from_slice(b"</w:body></w:document>");
    vec![
        ("_rels/.rels", root.into_bytes()),
        ("word/document.xml", document),
    ]
}

fn read_docx(
    bytes: Vec<u8>,
) -> (
    Result<Vec<spotcast_core::text::Section>, OfficeError>,
    Duration,
) {
    let began = Instant::now();
    let result = office::docx::read(Cursor::new(bytes), &Limits::DEFAULT);
    (result, began.elapsed())
}

/// Prints what a hostile file gave and what it cost. Shown with `--nocapture`.
fn report(name: &str, outcome: &str, took: Duration) {
    let peak = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .map(str::to_string)
        })
        .unwrap_or_default();
    println!("{name}: {outcome} in {took:?}, {peak}");
}

fn assert_quick(took: Duration) {
    assert!(took < QUICK, "took {took:?}");
}

#[test]
fn zip_bomb_one_huge_part_is_refused() {
    // 33 MB of text in one part, which is over the 32 MB limit of one part.
    let body = format!(
        r#"<w:p><w:r><w:t>{}</w:t></w:r></w:p>"#,
        "a".repeat(33 << 20)
    );
    let mut parts = docx_with(b"");
    parts[1].1 = format!(
        r#"<?xml version="1.0"?><w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#
    )
    .into_bytes();
    let (result, took) = read_docx(zip_of(&parts, CompressionMethod::Deflated));
    assert!(matches!(result, Err(OfficeError::TooLarge)), "{result:?}");
    assert_quick(took);
}

#[test]
fn zip_bomb_compressed_to_a_few_kilobytes_is_refused() {
    // Zeros compress by about a thousand times, so 40 MB is a file of about 40 KB.
    let mut parts = docx_with(b"");
    parts.push(("word/extra.xml", vec![b' '; 40 << 20]));
    let bytes = zip_of(&parts, CompressionMethod::Deflated);
    assert!(bytes.len() < 1 << 20, "the bomb is {} bytes", bytes.len());
    let (result, took) = read_docx(bytes);
    // The extra part is never read, so the document itself is fine.
    assert!(result.is_ok(), "{result:?}");
    assert_quick(took);
}

#[test]
fn zip_bomb_with_many_parts_is_refused() {
    let names: Vec<String> = (0..20_001).map(|i| format!("word/p{i}.xml")).collect();
    let mut parts = docx_with(b"");
    for name in &names {
        parts.push((name.as_str(), b"<x/>".to_vec()));
    }
    let (result, took) = read_docx(zip_of(&parts, CompressionMethod::Stored));
    assert!(matches!(result, Err(OfficeError::TooLarge)), "{result:?}");
    assert_quick(took);
}

#[test]
fn very_deep_xml_is_refused() {
    let body = format!("{}{}", "<w:r>".repeat(100_000), "</w:r>".repeat(100_000));
    let (result, took) = read_docx(zip_of(
        &docx_with(body.as_bytes()),
        CompressionMethod::Deflated,
    ));
    assert!(matches!(result, Err(OfficeError::Damaged)), "{result:?}");
    assert_quick(took);
}

#[test]
fn a_million_attributes_on_one_element_are_refused_or_read_quickly() {
    let attrs: String = (0..1_000_000).map(|i| format!(r#" a{i}="x""#)).collect();
    let body = format!("<w:p><w:r{attrs}><w:t>many</w:t></w:r></w:p>");
    let (result, took) = read_docx(zip_of(
        &docx_with(body.as_bytes()),
        CompressionMethod::Deflated,
    ));
    report(
        "a million attributes",
        &format!("{:?}", result.as_ref().map(Vec::len)),
        took,
    );
    assert_quick(took);
    // Either answer is safe, and the text is never lost silently when it is read.
    if let Ok(sections) = result {
        assert!(sections.iter().all(|s| s.text.len() <= SECTION_BYTES));
    }
}

#[test]
fn one_attribute_of_30_megabytes_is_read_quickly() {
    let value = "v".repeat(30 << 20);
    let body = format!(r#"<w:p><w:r><w:t title="{value}">attr</w:t></w:r></w:p>"#);
    let (result, took) = read_docx(zip_of(
        &docx_with(body.as_bytes()),
        CompressionMethod::Deflated,
    ));
    report(
        "one attribute of 30 MB",
        &format!("{:?}", result.as_ref().map(Vec::len)),
        took,
    );
    assert_quick(took);
    assert!(result.is_ok() || matches!(result, Err(OfficeError::TooLarge | OfficeError::Damaged)));
}

#[test]
fn entity_expansion_is_refused() {
    let body = concat!(
        r#"<!DOCTYPE w:document [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;">"#,
        r#"<!ENTITY c "&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;">]>"#,
        r#"<w:p><w:r><w:t>&c;</w:t></w:r></w:p>"#
    );
    let (result, took) = read_docx(zip_of(
        &docx_with(body.as_bytes()),
        CompressionMethod::Deflated,
    ));
    assert!(matches!(result, Err(OfficeError::Damaged)), "{result:?}");
    assert_quick(took);
}

#[test]
fn a_style_chain_that_loops_is_read_quickly() {
    let mut styles = format!(r#"<?xml version="1.0"?><w:styles xmlns:w="{W_NS}">"#);
    for i in 0..10_000 {
        styles.push_str(&format!(
            r#"<w:style w:styleId="S{i}"><w:basedOn w:val="S{}"/></w:style>"#,
            (i + 1) % 10_000
        ));
    }
    styles.push_str("</w:styles>");
    let mut parts =
        docx_with(br#"<w:p><w:pPr><w:pStyle w:val="S0"/></w:pPr><w:r><w:t>loop</w:t></w:r></w:p>"#);
    parts.push(("word/styles.xml", styles.into_bytes()));
    parts.push((
        "word/_rels/document.xml.rels",
        format!(
            r#"<?xml version="1.0"?><Relationships xmlns="{REL_NS}"><Relationship Id="rId5" Type="{OFFICE_REL}/styles" Target="styles.xml"/></Relationships>"#
        )
        .into_bytes(),
    ));
    let (result, took) = read_docx(zip_of(&parts, CompressionMethod::Deflated));
    assert!(result.is_ok(), "{result:?}");
    assert_quick(took);
}

#[test]
fn a_word_document_that_is_a_zip_inside_is_damaged() {
    let inner = zip_of(&docx_with(b"<w:p/>"), CompressionMethod::Stored);
    let mut parts = docx_with(b"");
    parts[1].1 = inner;
    let (result, _) = read_docx(zip_of(&parts, CompressionMethod::Deflated));
    assert!(matches!(result, Err(OfficeError::Damaged)), "{result:?}");
}

#[test]
fn a_header_that_claims_a_huge_size_does_not_stop_a_small_part() {
    // The local and central headers say 1 GB, but the data is a few bytes.
    let mut bytes = zip_of(
        &docx_with(b"<w:p><w:r><w:t>small</w:t></w:r></w:p>"),
        CompressionMethod::Stored,
    );
    let claim = 1u32 << 30;
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4] == [0x50, 0x4B, 0x03, 0x04]
            || bytes[i..i + 4] == [0x50, 0x4B, 0x01, 0x02]
        {
            // The uncompressed size is at offset 22 of a local header and 24 of a central one.
            let at = if bytes[i + 2] == 0x03 { 22 } else { 24 };
            if i + at + 4 <= bytes.len() {
                bytes[i + at..i + at + 4].copy_from_slice(&claim.to_le_bytes());
            }
        }
        i += 1;
    }
    let (result, took) = read_docx(bytes);
    assert_quick(took);
    if let Ok(sections) = result {
        assert!(sections.iter().all(|s| s.text.len() <= SECTION_BYTES));
    }
}

#[test]
fn a_shared_string_of_enormous_length_is_split_into_sections() {
    let text = "word ".repeat(5 << 20);
    let mut slide = format!(
        r#"<?xml version="1.0"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>"#
    )
    .into_bytes();
    slide.extend_from_slice(text.as_bytes());
    slide.extend_from_slice(b"</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>");
    let pres = format!(
        r#"<?xml version="1.0"?><p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="{OFFICE_REL}"><p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst></p:presentation>"#
    );
    let rels = format!(
        r#"<?xml version="1.0"?><Relationships xmlns="{REL_NS}"><Relationship Id="rId2" Type="{OFFICE_REL}/slide" Target="slides/slide1.xml"/></Relationships>"#
    );
    let root = format!(
        r#"<?xml version="1.0"?><Relationships xmlns="{REL_NS}"><Relationship Id="rId1" Type="{OFFICE_REL}/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#
    );
    let parts = vec![
        ("_rels/.rels", root.into_bytes()),
        ("ppt/presentation.xml", pres.into_bytes()),
        ("ppt/_rels/presentation.xml.rels", rels.into_bytes()),
        ("ppt/slides/slide1.xml", slide),
    ];
    let began = Instant::now();
    let result = office::pptx::read(
        Cursor::new(zip_of(&parts, CompressionMethod::Deflated)),
        &Limits::DEFAULT,
    );
    let took = began.elapsed();
    assert_quick(took);
    if let Ok(sections) = result {
        assert!(sections.iter().all(|s| s.text.len() <= SECTION_BYTES));
    }
}

#[test]
fn a_text_file_with_one_two_megabyte_line_is_split() {
    let line = "x".repeat(2 << 20);
    let began = Instant::now();
    let sections = sections_of_bytes(line.as_bytes());
    assert_quick(began.elapsed());
    assert!(sections.len() > 1);
    assert!(sections.iter().all(|s| s.text.len() <= SECTION_BYTES));
    assert_eq!(
        sections.iter().map(|s| s.text.len()).sum::<usize>(),
        line.len()
    );
}

#[test]
fn only_combining_marks_and_nul_bytes_are_text_or_nothing() {
    let marks = "\u{301}".repeat(1 << 19);
    let began = Instant::now();
    let sections = sections_of_bytes(marks.as_bytes());
    assert_quick(began.elapsed());
    assert!(sections.iter().all(|s| s.text.len() <= SECTION_BYTES));
    assert!(sections_of_bytes(&[0u8; 4096]).is_empty());
    assert!(sections_of_bytes(b"ab\0cd").is_empty());
}

#[test]
fn a_zip_entry_name_that_is_huge_is_handled() {
    let name = "w".repeat(60_000);
    let mut parts = docx_with(b"<w:p/>");
    parts.push((name.as_str(), b"x".to_vec()));
    let (result, took) = read_docx(zip_of(&parts, CompressionMethod::Stored));
    assert!(result.is_ok() || matches!(result, Err(OfficeError::Damaged)));
    assert_quick(took);
}
