//! Shared parts of the PDF tests: small valid PDFs, and the reader child run on one file
//! the way the engine runs it. Used by the fuzz and the hostile-file tests.
#![allow(dead_code)]

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::fuzz_common::Rng;
use spotcast_models::ModelStore;

/// The engine's limit for one PDF.
pub const FILE_LIMIT: Duration = Duration::from_secs(120);

/// A small valid PDF with one or more pages of Helvetica text.
pub fn sample_pdf(rng: &mut Rng) -> Vec<u8> {
    let pages = 1 + rng.below(4);
    let mut objects: Vec<String> = Vec::new();
    let mut kids = String::new();
    for p in 0..pages {
        let content_obj = 4 + 2 * p;
        let _ = write!(kids, "{} 0 R ", 3 + 2 * p);
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_obj} 0 R /Resources << /Font << /F1 {} 0 R >> >> >>",
            4 + 2 * pages
        ));
        let text = format!("BT /F1 24 Tf 72 712 Td (page {p} words here) Tj ET");
        objects.push(format!(
            "<< /Length {} >>\nstream\n{text}\nendstream",
            text.len()
        ));
    }
    let mut out_objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            kids.trim_end()
        ),
    ];
    out_objects.extend(objects);
    out_objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in out_objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// The pdfium library file, when it is installed.
pub fn library_file() -> Option<PathBuf> {
    let dir = std::env::var_os("SPOTCAST_MODELS_DIR").filter(|v| !v.is_empty())?;
    ModelStore::at(&dir).installed_pdfium()
}

/// Runs the reader child on one file. Returns the outcome and how long it took.
pub fn run_reader(library: &Path, pdf: &Path) -> (Outcome, Duration) {
    let began = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_spotcastd"))
        .arg("--read-pdf")
        .arg(library)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(pdf.to_str().unwrap().as_bytes());
    }
    // Reads the output in a thread, so that a child that prints a lot cannot block.
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut text);
        text
    });
    let deadline = Instant::now() + FILE_LIMIT;
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break Some(status),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    };
    let text = reader.join().unwrap_or_default();
    let took = began.elapsed();
    let outcome = match status {
        None => Outcome::Hang,
        Some(status) if status.success() && text.contains("\"done\"") => Outcome::Read,
        Some(status) if status.code().is_some() && text.contains("\"error\"") => Outcome::Refused,
        Some(_) => Outcome::Crash,
    };
    (outcome, took)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The child read the pages and said so.
    Read,
    /// The child said the file cannot be read: damaged, encrypted or no library.
    Refused,
    /// The child died without saying anything: a crash, or the memory cap.
    Crash,
    Hang,
}
