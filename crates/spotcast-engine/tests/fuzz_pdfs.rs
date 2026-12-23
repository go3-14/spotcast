//! Fuzz cases for PDF reading. Each case takes a small valid PDF, changes it, and runs the
//! real reader child (`spotcastd --read-pdf`) on it, as the engine does. The child is a
//! separate process, so a crash costs that case only. The engine's limit per file is 120
//! seconds; a child that is still running after that is killed and counted as a hang.
//!
//! The library is looked for in `SPOTCAST_MODELS_DIR` only. Without it the test is skipped,
//! and it fails when `SPOTCAST_REQUIRE_PDFIUM=1`. Cases: `SPOTCAST_FUZZ_CASES` (default 50
//! for CI), `SPOTCAST_FUZZ_SEED`, and `SPOTCAST_FUZZ_START` to run one case again.
#![cfg(unix)]

#[path = "../../spotcast-core/tests/fuzz_common/mod.rs"]
mod fuzz_common;
mod pdf_common;

use std::time::Duration;

use fuzz_common::{Rng, config, mutate_bytes};
use pdf_common::{FILE_LIMIT, Outcome, library_file, run_reader, sample_pdf};

/// The pass mark for the engine's own time on one file, which a child should beat.
const SLOW: Duration = Duration::from_secs(10);

/// Changes a PDF: its bytes, or one of its structures (loops, huge counts, deep nesting).
fn mutate_pdf(rng: &mut Rng, pdf: &mut Vec<u8>, donor: &[u8]) {
    let text = String::from_utf8_lossy(pdf).into_owned();
    let replacement = match rng.below(8) {
        0 => Some(text.replacen("/Kids [", "/Kids [2 0 R ", 1)),
        1 => Some(text.replacen("/Count 1", "/Count 100000", 1)),
        2 => Some(text.replacen("/Kids [", &format!("/Kids [{}", "[".repeat(3000)), 1)),
        3 => Some(text.replacen(
            "/MediaBox [0 0 612 792]",
            "/MediaBox [0 0 1000000000 1000000000]",
            1,
        )),
        4 => Some(text.replacen("startxref", "startxref\n999999999", 1)),
        5 => Some(text.replacen("/Font", "/Font /Prev -1 /Font", 1)),
        _ => None,
    };
    match replacement {
        Some(changed) if changed != text => *pdf = changed.into_bytes(),
        _ => mutate_bytes(rng, pdf, donor),
    }
}

#[test]
fn fuzz_pdf_files() {
    let Some(library) = library_file() else {
        if std::env::var("SPOTCAST_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("fuzz_pdf_files: the PDF library is not installed under SPOTCAST_MODELS_DIR");
        }
        eprintln!(
            "fuzz_pdf_files: skipped, the PDF library is not installed under SPOTCAST_MODELS_DIR"
        );
        return;
    };
    let (seed, start, cases) = config();
    let cases = if std::env::var_os("SPOTCAST_FUZZ_CASES").is_some() {
        cases
    } else {
        50
    };
    let dir = tempfile::tempdir().unwrap();
    let pdf_path = dir.path().join("case.pdf");
    let mut counts = [0u64; 4];
    let mut worst = Duration::ZERO;
    let mut slow = 0u64;
    let mut failures = Vec::new();
    let samples: Vec<Vec<u8>> = (0..8)
        .map(|i| sample_pdf(&mut Rng::new(seed ^ i)))
        .collect();
    for index in start..start + cases {
        let mut rng = Rng::for_case(seed, index);
        let mut pdf = samples[rng.below(samples.len())].clone();
        let donor = samples[rng.below(samples.len())].clone();
        if rng.one_in(4) {
            pdf = sample_pdf(&mut rng);
        }
        mutate_pdf(&mut rng, &mut pdf, &donor);
        std::fs::write(&pdf_path, &pdf).unwrap();
        let (outcome, took) = run_reader(&library, &pdf_path);
        worst = worst.max(took);
        if took > SLOW {
            slow += 1;
        }
        counts[outcome as usize] += 1;
        if outcome == Outcome::Hang {
            failures.push(format!("case {index} did not finish in {FILE_LIMIT:?}"));
        }
    }
    let summary = format!(
        "seed {seed:#x}, cases {start}..{}: read {}, refused {}, crashed {} (child died), hung {}; slower than 10 s: {slow}; worst child time {worst:?}",
        start + cases,
        counts[Outcome::Read as usize],
        counts[Outcome::Refused as usize],
        counts[Outcome::Crash as usize],
        counts[Outcome::Hang as usize],
    );
    println!("{summary}");
    assert!(failures.is_empty(), "{summary}\n{}", failures.join("\n"));
}

/// The unchanged samples must be read, or the cases would test nothing.
#[test]
fn the_samples_are_read_by_the_child() {
    let Some(library) = library_file() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.pdf");
    std::fs::write(&path, sample_pdf(&mut Rng::new(1))).unwrap();
    assert_eq!(run_reader(&library, &path).0, Outcome::Read);
}
