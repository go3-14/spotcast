//! Hand-made hostile PDFs, run through the reader child as the engine runs it. Each one
//! must end: the child reads the file or says it cannot, and it never hangs or dies. The
//! memory cap of the child is checked with a stream that would unpack to more than 1 GiB;
//! that test makes 1.5 GB of data and runs only with `SPOTCAST_BIG_PDF=1`.
//! The library is looked for in `SPOTCAST_MODELS_DIR`; without it the tests are skipped,
//! and they fail when `SPOTCAST_REQUIRE_PDFIUM=1`.
#![cfg(unix)]

#[path = "../../spotcast-core/tests/fuzz_common/mod.rs"]
mod fuzz_common;
mod pdf_common;

use std::io::Write;
use std::time::Duration;

use pdf_common::{Outcome, library_file, run_reader};

/// Builds a PDF from its objects, numbered from 1, with a correct cross-reference table.
fn build(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn text(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

/// A catalog, a page tree with `kids` as its Kids array and `count` pages, then `extra`.
fn tree(kids: &str, count: usize, extra: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut objects = vec![
        text("<< /Type /Catalog /Pages 2 0 R >>"),
        text(&format!("<< /Type /Pages /Kids [{kids}] /Count {count} >>")),
    ];
    objects.extend_from_slice(extra);
    objects
}

fn page(media: &str, contents: usize) -> Vec<u8> {
    text(&format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [{media}] /Contents {contents} 0 R >>"
    ))
}

fn content(stream: &str) -> Vec<u8> {
    let mut out = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
    out.extend_from_slice(stream.as_bytes());
    out.extend_from_slice(b"\nendstream");
    out
}

/// Writes the PDF to a file in a temporary folder and runs the reader on it.
fn read(name: &str, bytes: &[u8]) -> Option<(Outcome, Duration)> {
    let library = library_file()?;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    Some(run_reader(&library, &path))
}

/// The usual check: the child ends by reading the file or by saying it cannot.
fn must_end(name: &str, bytes: &[u8]) {
    let Some((outcome, took)) = read(name, bytes) else {
        skip(name);
        return;
    };
    println!("{name}: {outcome:?} in {took:?}");
    assert!(
        matches!(outcome, Outcome::Read | Outcome::Refused),
        "{name}: the reader {outcome:?} after {took:?}"
    );
    assert!(took < fuzz_common::CASE_LIMIT * 12, "{name}: took {took:?}");
}

fn skip(name: &str) {
    if std::env::var("SPOTCAST_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{name}: the PDF library is not installed under SPOTCAST_MODELS_DIR");
    }
    eprintln!("{name}: skipped, the PDF library is not installed under SPOTCAST_MODELS_DIR");
}

#[test]
fn a_page_tree_that_loops_ends() {
    let objects = tree(
        "2 0 R 3 0 R",
        2,
        &[page("0 0 612 792", 4), content("BT (loop) Tj ET")],
    );
    must_end("loop.pdf", &build(&objects));
}

#[test]
fn a_hundred_thousand_pages_end() {
    let mut kids = String::new();
    let mut extra = Vec::new();
    for i in 0..100_000 {
        kids.push_str(&format!("{} 0 R ", i + 3));
        extra.push(text("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1 1] >>"));
    }
    let objects = tree(&kids, 100_000, &extra);
    must_end("hundred-thousand.pdf", &build(&objects));
}

#[test]
fn deeply_nested_arrays_end() {
    let depth = 100_000;
    let nested = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let objects = tree(
        "3 0 R",
        1,
        &[text(&format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Junk {nested} >>"
        ))],
    );
    must_end("nested.pdf", &build(&objects));
}

#[test]
fn a_page_of_a_billion_points_ends() {
    let objects = tree(
        "3 0 R",
        1,
        &[
            page("0 0 1000000000 1000000000", 4),
            content("BT /F1 12 Tf 0 0 Td (big) Tj ET"),
        ],
    );
    must_end("billion.pdf", &build(&objects));
}

#[test]
fn broken_cross_references_end() {
    let mut bytes = build(&tree(
        "3 0 R",
        1,
        &[page("0 0 612 792", 4), content("BT (x) Tj ET")],
    ));
    // Every offset in the table now points at nothing.
    let start = bytes.windows(4).position(|w| w == b"xref").unwrap();
    for b in &mut bytes[start..] {
        if *b == b'1' {
            *b = b'9';
        }
    }
    must_end("xref.pdf", &bytes);
}

#[test]
fn a_picture_with_a_huge_claimed_size_ends() {
    let image = text(
        "<< /Type /XObject /Subtype /Image /Width 100000 /Height 100000 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Length 10 >>\nstream\n0123456789\nendstream",
    );
    let objects = tree(
        "3 0 R",
        1,
        &[
            text(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>",
            ),
            content("q 612 0 0 792 0 0 cm /Im1 Do Q"),
            image,
        ],
    );
    must_end("picture.pdf", &build(&objects));
}

#[test]
fn a_stream_of_64_megabytes_is_read() {
    // A large but ordinary content stream, flate-compressed: the child must read it.
    let mut stream = b"BT /F1 12 Tf 72 700 Td (".to_vec();
    stream.extend(std::iter::repeat_n(b'a', 64 << 20));
    stream.extend_from_slice(b") Tj ET");
    let compressed = {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&stream).unwrap();
        encoder.finish().unwrap()
    };
    let mut body = format!(
        "<< /Length {} /Filter /FlateDecode >>\nstream\n",
        compressed.len()
    )
    .into_bytes();
    body.extend_from_slice(&compressed);
    body.extend_from_slice(b"\nendstream");
    let objects = tree("3 0 R", 1, &[page("0 0 612 792", 4), body]);
    let Some((outcome, took)) = read("big-stream.pdf", &build(&objects)) else {
        skip("big-stream.pdf");
        return;
    };
    println!("big-stream.pdf: {outcome:?} in {took:?}");
    assert_eq!(outcome, Outcome::Read);
}

#[test]
fn a_file_of_two_thousand_pages_is_read() {
    let mut kids = String::new();
    let mut extra = Vec::new();
    for i in 0..2000 {
        kids.push_str(&format!("{} 0 R ", i + 4));
        extra.push(page("0 0 612 792", 3));
        let _ = i;
    }
    let mut objects = tree(&kids, 2000, &[content("BT (page) Tj ET")]);
    objects.extend(extra);
    let Some((outcome, took)) = read("two-thousand.pdf", &build(&objects)) else {
        skip("two-thousand.pdf");
        return;
    };
    println!("two-thousand.pdf: {outcome:?} in {took:?}");
    assert_eq!(outcome, Outcome::Read);
}

/// A stream that unpacks to more than the child's 1 GiB memory cap. The child must stop
/// itself: it must not read the file, and it must not hang or take the machine's memory.
#[test]
fn a_stream_bomb_over_the_memory_cap_is_stopped() {
    if std::env::var("SPOTCAST_BIG_PDF").as_deref() != Ok("1") {
        println!("skipped: set SPOTCAST_BIG_PDF=1 to make the 1.5 GB stream bomb");
        return;
    }
    let chunk = vec![0u8; 1 << 20];
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for _ in 0..1536 {
        encoder.write_all(&chunk).unwrap();
    }
    let compressed = encoder.finish().unwrap();
    let mut body = format!(
        "<< /Length {} /Filter /FlateDecode >>\nstream\n",
        compressed.len()
    )
    .into_bytes();
    body.extend_from_slice(&compressed);
    body.extend_from_slice(b"\nendstream");
    let objects = tree("3 0 R", 1, &[page("0 0 612 792", 4), body]);
    let Some((outcome, took)) = read("bomb.pdf", &build(&objects)) else {
        skip("bomb.pdf");
        return;
    };
    println!("bomb.pdf: {outcome:?} in {took:?}");
    // Without the cap the reader reads this file (checked once: 8 GB cap, then Read).
    assert!(
        matches!(outcome, Outcome::Crash | Outcome::Refused),
        "the bomb was read in full after {took:?}: the memory cap did not stop it"
    );
}
