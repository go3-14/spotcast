//! Fuzz cases for the text reader and the Word and PowerPoint readers. Each case builds a
//! valid file, changes it, and reads it. Parts of a zip archive are changed inside and packed
//! again, so that the checksums are right and the damage reaches the XML. The cases run in
//! a helper process; see `fuzz_common`. Run more with `SPOTCAST_FUZZ_CASES`.
//! Run one case again with `SPOTCAST_FUZZ_SEED` and `SPOTCAST_FUZZ_START`.

mod fuzz_common;

use std::io::{Cursor, Write};

use fuzz_common::{Rng, drive, mutate_bytes};
use spotcast_core::office::{self, Limits};
use spotcast_core::text::{SECTION_BYTES, sections_of_bytes};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

type Parts = Vec<(String, Vec<u8>)>;

const REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const P_NS: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";

fn words(rng: &mut Rng) -> String {
    const WORDS: &[&str] = &[
        "alpha",
        "beta",
        "café",
        "naïve",
        "résumé",
        "日本語",
        "e\u{301}",
        "tab\tsep",
        "amp &amp; x",
        "ok",
        "one",
        "two",
        "three",
        "\u{7}bell",
        "\u{200B}zero",
        "emoji 🙂",
    ];
    let n = 1 + rng.below(40);
    (0..n)
        .map(|_| *rng.pick(WORDS))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A valid Word document with a few headings, paragraphs, a table and a style chain.
fn docx_parts(rng: &mut Rng) -> Parts {
    let mut body = String::new();
    for i in 0..1 + rng.below(8) {
        let style = if rng.one_in(3) { "Heading1" } else { "Normal" };
        body.push_str(&format!(
            r#"<w:p><w:pPr><w:pStyle w:val="{style}"/></w:pPr><w:r><w:t xml:space="preserve">Part {i} {}</w:t></w:r></w:p>"#,
            words(rng)
        ));
    }
    body.push_str(&format!(
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        words(rng)
    ));
    vec![
        ("_rels/.rels".into(), rels(&[("rId1", &format!("{OFFICE_REL}/officeDocument"), "word/document.xml")]).into_bytes()),
        (
            "word/_rels/document.xml.rels".into(),
            rels(&[("rId5", &format!("{OFFICE_REL}/styles"), "styles.xml")]).into_bytes(),
        ),
        (
            "word/document.xml".into(),
            format!(r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#).into_bytes(),
        ),
        (
            "word/styles.xml".into(),
            format!(
                r#"<?xml version="1.0"?><w:styles xmlns:w="{W_NS}"><w:style w:styleId="Heading1"><w:name w:val="heading 1"/></w:style><w:style w:styleId="Normal"><w:basedOn w:val="Base"/></w:style><w:style w:styleId="Base"><w:name w:val="Normal"/></w:style></w:styles>"#
            )
            .into_bytes(),
        ),
    ]
}

/// A valid PowerPoint presentation with one or two slides.
fn pptx_parts(rng: &mut Rng) -> Parts {
    let slides = 1 + rng.below(2);
    let mut ids = String::new();
    let mut rel_list = String::new();
    let mut parts: Parts = Vec::new();
    for n in 1..=slides {
        ids.push_str(&format!(
            r#"<p:sldId id="{}" r:id="rId{}"/>"#,
            255 + n,
            10 + n
        ));
        rel_list.push_str(&format!(
            r#"<Relationship Id="rId{}" Type="{OFFICE_REL}/slide" Target="slides/slide{n}.xml"/>"#,
            10 + n
        ));
        parts.push((
            format!("ppt/slides/slide{n}.xml"),
            format!(
                r#"<?xml version="1.0"?><p:sld xmlns:p="{P_NS}" xmlns:a="{A_NS}"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#,
                words(rng)
            )
            .into_bytes(),
        ));
    }
    let mut out = vec![
        ("_rels/.rels".into(), rels(&[("rId1", &format!("{OFFICE_REL}/officeDocument"), "ppt/presentation.xml")]).into_bytes()),
        (
            "ppt/presentation.xml".into(),
            format!(r#"<?xml version="1.0"?><p:presentation xmlns:p="{P_NS}" xmlns:r="{OFFICE_REL}"><p:sldIdLst>{ids}</p:sldIdLst></p:presentation>"#).into_bytes(),
        ),
        (
            "ppt/_rels/presentation.xml.rels".into(),
            format!(r#"<?xml version="1.0"?><Relationships xmlns="{REL_NS}">{rel_list}</Relationships>"#).into_bytes(),
        ),
    ];
    out.extend(parts);
    out
}

/// The relationships file with the given (id, type, target) triples.
fn rels(items: &[(&str, &str, &str)]) -> String {
    let body: String = items
        .iter()
        .map(|(id, kind, target)| {
            format!(r#"<Relationship Id="{id}" Type="{kind}" Target="{target}"/>"#)
        })
        .collect();
    format!(r#"<?xml version="1.0"?><Relationships xmlns="{REL_NS}">{body}</Relationships>"#)
}

/// Packs parts into a zip archive, some stored and some compressed.
fn pack(rng: &mut Rng, parts: &Parts) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in parts {
        let method = if rng.one_in(4) {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        zip.start_file(
            name.as_str(),
            SimpleFileOptions::default().compression_method(method),
        )
        .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// XML that is hostile in one way or another, to put into a part.
fn hostile_xml(rng: &mut Rng) -> Vec<u8> {
    let limit = if rng.one_in(10) { 20_000 } else { 300 };
    let n = 1 + rng.below(limit);
    match rng.below(9) {
        0 => format!("{}{}", "<w:r>".repeat(n), "</w:r>".repeat(n)).into_bytes(),
        1 => {
            let attrs: String = (0..n).map(|i| format!(r#" a{i}="x""#)).collect();
            format!("<w:r{attrs}><w:t>attributes</w:t></w:r>").into_bytes()
        }
        2 => format!(
            r#"<w:t a="{}">long</w:t>"#,
            "v".repeat(1 + rng.below(1 << 20))
        )
        .into_bytes(),
        3 => format!("<w:t>{}</w:t>", "&amp;&lt;&#x41;".repeat(n)).into_bytes(),
        4 => b"<w:t>&#xFFFFFFFF;&undefined;</w:t>".to_vec(),
        5 => format!(
            "<!DOCTYPE w:document [<!ENTITY a \"aa\"><!ENTITY b \"&a;&a;&a;\">]><w:t>&b;</w:t>"
        )
        .into_bytes(),
        6 => format!("<w:t><![CDATA[{}]]></w:t>", "cdata ".repeat(n)).into_bytes(),
        7 => format!("<w:p><w:r><w:t>{}", "truncated ".repeat(n)).into_bytes(),
        _ => format!("<w:t>{}</w:t>", words(rng).repeat(1 + rng.below(50))).into_bytes(),
    }
}

/// Changes one part, inside its XML or its bytes.
fn change_part(rng: &mut Rng, parts: &mut Parts) {
    let i = rng.below(parts.len());
    let donor = parts[rng.below(parts.len())].1.clone();
    let data = &mut parts[i].1;
    if rng.one_in(2) {
        let at = rng.below(data.len() + 1);
        let extra = hostile_xml(rng);
        data.splice(at..at, extra);
    } else {
        mutate_bytes(rng, data, &donor);
    }
}

/// Reads a generated document, which may be changed, and checks what came out.
fn check_document(bytes: Vec<u8>, pptx: bool) {
    let limits = Limits::DEFAULT;
    let result = if pptx {
        office::pptx::read(Cursor::new(bytes), &limits)
    } else {
        office::docx::read(Cursor::new(bytes), &limits)
    };
    if let Ok(sections) = result {
        for section in &sections {
            assert!(
                section.text.len() <= SECTION_BYTES,
                "a section is longer than the limit"
            );
        }
    }
}

fn office_case(rng: &mut Rng, pptx: bool) {
    let mut parts = if pptx {
        pptx_parts(rng)
    } else {
        docx_parts(rng)
    };
    let mut bytes = match rng.below(10) {
        0..=2 => {
            // Bytes of the whole archive, which mostly fails in the zip layer.
            let mut raw = pack(rng, &parts);
            let donor = pack(rng, &parts);
            mutate_bytes(rng, &mut raw, &donor);
            raw
        }
        _ => {
            for _ in 0..1 + rng.below(3) {
                change_part(rng, &mut parts);
            }
            pack(rng, &parts)
        }
    };
    if rng.one_in(10) {
        // Sizes in the headers that lie: the reader must not trust them.
        let at = rng.below(bytes.len().max(1));
        let end = (at + 4).min(bytes.len());
        for byte in &mut bytes[at..end] {
            *byte = rng.next() as u8;
        }
    }
    check_document(bytes, pptx);
}

fn text_case(rng: &mut Rng) {
    let mut bytes: Vec<u8> = match rng.below(6) {
        0 => words(rng).into_bytes(),
        1 => {
            let mut b = vec![0xFF, 0xFE];
            b.extend(words(rng).encode_utf16().flat_map(u16::to_le_bytes));
            b
        }
        2 => {
            let mut b = vec![0xFE, 0xFF];
            b.extend(words(rng).encode_utf16().flat_map(u16::to_be_bytes));
            b
        }
        3 => (0..rng.below(4096)).map(|_| rng.next() as u8).collect(),
        4 => format!("{}\n", words(rng))
            .repeat(1 + rng.below(3000))
            .into_bytes(),
        _ => vec![b'x'; rng.below(3 << 20)],
    };
    let donor = words(rng).into_bytes();
    if rng.one_in(2) {
        mutate_bytes(rng, &mut bytes, &donor);
    }
    for section in sections_of_bytes(&bytes) {
        assert!(section.text.len() <= SECTION_BYTES);
    }
}

#[test]
fn fuzz_text_files() {
    drive("fuzz_text_files", |rng, _| text_case(rng));
}

#[test]
fn fuzz_word_files() {
    drive("fuzz_word_files", |rng, _| office_case(rng, false));
}

#[test]
fn fuzz_powerpoint_files() {
    drive("fuzz_powerpoint_files", |rng, _| office_case(rng, true));
}

/// The unchanged samples must read, or the cases would test nothing past the zip layer.
#[test]
fn the_samples_are_valid_files() {
    let mut rng = Rng::new(9);
    for _ in 0..20 {
        let parts = docx_parts(&mut rng);
        let docx = pack(&mut rng, &parts);
        let sections = office::docx::read(Cursor::new(docx), &Limits::DEFAULT).unwrap();
        assert!(!sections.is_empty());
        let parts = pptx_parts(&mut rng);
        let pptx = pack(&mut rng, &parts);
        let sections = office::pptx::read(Cursor::new(pptx), &Limits::DEFAULT).unwrap();
        assert!(!sections.is_empty());
    }
}
