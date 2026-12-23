//! Shared parts of the fuzz harnesses for the file readers. Every case is made from a seed
//! and its index, so a case can be run again alone. The cases run in a helper process,
//! which this same test binary starts: a case that aborts the process (out of memory,
//! stack overflow) or never ends is then found, and its index and seed are reported.
//!
//! Environment:
//! - `SPOTCAST_FUZZ_SEED`: the seed (default fixed, so CI runs the same cases every time).
//! - `SPOTCAST_FUZZ_CASES`: how many cases (default small, for CI).
//! - `SPOTCAST_FUZZ_START`: the first case index (default 0), to run one case again.
//!
//! The readers are tested through `#[path]` from the other crates, so this file uses only
//! the standard library.
#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A case that takes longer than this is a failure, as the pass mark for one file.
pub const CASE_LIMIT: Duration = Duration::from_secs(10);
/// Default seed, so that a CI run is the same every time.
pub const DEFAULT_SEED: u64 = 0x5EED_2026;
/// Default number of cases in a quick run.
pub const DEFAULT_CASES: u64 = 2_000;
/// Largest output of one mutation, so that a case stays quick.
const MAX_MUTANT: usize = 8 << 20;

const CHILD_VAR: &str = "SPOTCAST_FUZZ_CHILD";
const START_VAR: &str = "SPOTCAST_FUZZ_START";
const COUNT_VAR: &str = "SPOTCAST_FUZZ_COUNT";
const SEED_VAR: &str = "SPOTCAST_FUZZ_SEED_CHILD";
const MARK: &str = "SPOTCAST_FUZZ";

/// SplitMix64. Small, fast and fully determined by its seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    /// The generator for one case: the seed mixed with the case index.
    pub fn for_case(seed: u64, index: u64) -> Self {
        let mut rng = Rng(seed ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        rng.next();
        rng
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`. `n` must be at least 1.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// True in about one case out of `n`.
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// The seed and case range from the environment, as `(seed, start, cases)`.
pub fn config() -> (u64, u64, u64) {
    (
        env_number("SPOTCAST_FUZZ_SEED").unwrap_or(DEFAULT_SEED),
        env_number("SPOTCAST_FUZZ_START").unwrap_or(0),
        env_number("SPOTCAST_FUZZ_CASES").unwrap_or(DEFAULT_CASES),
    )
}

fn env_number(name: &str) -> Option<u64> {
    let text = std::env::var(name).ok()?;
    let text = text.trim();
    match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

/// Runs `cases` cases of `body` in a helper process and checks each one. `test_name` is the
/// name of the test that calls this, so the helper can run it. `body` gets the generator of
/// the case and the case index; it must not print, and it must not keep anything between
/// cases. Returns the summary, and panics if a case failed.
pub fn drive(test_name: &str, body: fn(&mut Rng, u64)) -> String {
    if std::env::var_os(CHILD_VAR).is_some() {
        run_helper(body);
        return String::new();
    }
    let (seed, start, cases) = config();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_VAR, "1")
        .env(SEED_VAR, seed.to_string())
        .env(START_VAR, start.to_string())
        .env(COUNT_VAR, cases.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut last_case: Option<u64> = None;
    let mut done: Option<String> = None;
    let mut failure: Option<String> = None;
    loop {
        // Each case first prints its index, so no news for CASE_LIMIT means a hang.
        match rx.recv_timeout(CASE_LIMIT + Duration::from_secs(5)) {
            Ok(line) => {
                let Some(rest) = line.strip_prefix(MARK).map(str::trim) else {
                    continue;
                };
                if let Some(index) = rest.strip_prefix("case ") {
                    last_case = index.parse().ok();
                } else if let Some(text) = rest.strip_prefix("done ") {
                    done = Some(text.to_string());
                } else {
                    failure = Some(rest.to_string());
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                failure = Some(format!("a case did not finish in {CASE_LIMIT:?}"));
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait().unwrap();
    if done.is_none() && failure.is_none() {
        failure = Some(format!(
            "the helper process ended without finishing ({status})"
        ));
    }
    let summary = format!(
        "seed {seed:#x}, cases {start}..{}: {}",
        start + cases,
        done.as_deref().unwrap_or("not finished")
    );
    if let Some(problem) = failure {
        let at = last_case.map_or_else(
            || "before the first case".to_string(),
            |i| format!("case {i}"),
        );
        panic!(
            "{summary}\nFAILED: {problem}; last started {at}. Run it alone with SPOTCAST_FUZZ_SEED={seed:#x} SPOTCAST_FUZZ_START=<index> SPOTCAST_FUZZ_CASES=1"
        );
    }
    println!("{summary}");
    summary
}

fn run_helper(body: fn(&mut Rng, u64)) {
    let seed = env_number(SEED_VAR).unwrap_or(DEFAULT_SEED);
    let start = env_number(START_VAR).unwrap_or(0);
    let count = env_number(COUNT_VAR).unwrap_or(DEFAULT_CASES);
    let mut worst = Duration::ZERO;
    for index in start..start + count {
        println!("{MARK} case {index}");
        let began = Instant::now();
        let mut rng = Rng::for_case(seed, index);
        let outcome = catch_unwind(AssertUnwindSafe(|| body(&mut rng, index)));
        let took = began.elapsed();
        worst = worst.max(took);
        if outcome.is_err() {
            println!("{MARK} panic in case {index}");
            std::process::exit(3);
        }
        if took > CASE_LIMIT {
            println!("{MARK} slow case {index} took {took:?}");
            std::process::exit(4);
        }
    }
    println!(
        "{MARK} done {count} cases, worst case {worst:?}, peak memory {}",
        peak_memory()
    );
}

/// The largest resident memory of this process so far, from `/proc`, or "unknown".
pub fn peak_memory() -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|l| l.starts_with("VmHWM:"))
                .map(|l| l.trim_start_matches("VmHWM:").trim().to_string())
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// Changes the bytes of a file in one of several ways: flipped, cut, repeated, spliced,
/// with extreme or wrong numbers. `donor` is another file, for splicing.
pub fn mutate_bytes(rng: &mut Rng, data: &mut Vec<u8>, donor: &[u8]) {
    for _ in 0..1 + rng.below(3) {
        match rng.below(9) {
            0 => {
                for _ in 0..1 + rng.below(8) {
                    if !data.is_empty() {
                        let i = rng.below(data.len());
                        data[i] ^= 1 << rng.below(8);
                    }
                }
            }
            1 => {
                if data.len() >= 4 {
                    let i = rng.below(data.len() - 3);
                    let value: [u8; 4] = *rng.pick(&[
                        [0xFF; 4],
                        [0x7F, 0xFF, 0xFF, 0xFF],
                        [0x80, 0, 0, 0],
                        [0, 0, 0, 0],
                        [0xFF, 0xFF, 0xFF, 0x7F],
                    ]);
                    data[i..i + 4].copy_from_slice(&value);
                }
            }
            2 => {
                let keep = rng.below(data.len() + 1);
                data.truncate(keep);
            }
            3 => {
                if !data.is_empty() {
                    let start = rng.below(data.len());
                    let len = 1 + rng.below((data.len() - start).min(64 * 1024));
                    let piece = data[start..start + len].to_vec();
                    let times = 1 + rng.below(64);
                    let at = rng.below(data.len() + 1);
                    let mut grown = Vec::with_capacity(piece.len() * times);
                    for _ in 0..times {
                        grown.extend_from_slice(&piece);
                    }
                    if data.len() + grown.len() <= MAX_MUTANT {
                        data.splice(at..at, grown);
                    }
                }
            }
            4 => {
                if !data.is_empty() {
                    let start = rng.below(data.len());
                    let end = (start + 1 + rng.below(4096)).min(data.len());
                    data.drain(start..end);
                }
            }
            5 => {
                let at = rng.below(data.len() + 1);
                let len = 1 + rng.below(256);
                let extra = rng.bytes(len);
                data.splice(at..at, extra);
            }
            6 => {
                if !donor.is_empty() {
                    let cut = rng.below(data.len() + 1);
                    let from = rng.below(donor.len());
                    let mut spliced = data[..cut].to_vec();
                    spliced.extend_from_slice(&donor[from..]);
                    if spliced.len() <= MAX_MUTANT {
                        *data = spliced;
                    }
                }
            }
            7 => {
                // A repeated copy of the whole file, as a file that unpacks into itself.
                let times = 2 + rng.below(8);
                if data.len() * times <= MAX_MUTANT {
                    *data = data.repeat(times);
                }
            }
            _ => {
                // Random bytes in the middle, as a file that is mostly noise.
                if !data.is_empty() {
                    let i = rng.below(data.len());
                    let end = (i + rng.below(512)).min(data.len());
                    for byte in &mut data[i..end] {
                        *byte = rng.next() as u8;
                    }
                }
            }
        }
    }
}

/// The CRC-32 of PNG chunks.
pub fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}

/// One PNG chunk: its type and its data.
pub struct Chunk {
    pub kind: [u8; 4],
    pub data: Vec<u8>,
}

/// Splits a PNG into chunks. None if the signature or a length is wrong.
pub fn png_chunks(png: &[u8]) -> Option<Vec<Chunk>> {
    const SIGNATURE: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if !png.starts_with(SIGNATURE) {
        return None;
    }
    let mut chunks = Vec::new();
    let mut at = SIGNATURE.len();
    while at + 12 <= png.len() {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().ok()?) as usize;
        let kind: [u8; 4] = png[at + 4..at + 8].try_into().ok()?;
        let end = at + 8 + len;
        if end + 4 > png.len() {
            return None;
        }
        chunks.push(Chunk {
            kind,
            data: png[at + 8..end].to_vec(),
        });
        at = end + 4;
    }
    Some(chunks)
}

/// Writes PNG chunks again, with correct CRCs, so that the damage is in the chunks and not
/// in the checksums. A chunk of `kind` gets a bad CRC now and then, to test that too.
pub fn png_bytes(rng: &mut Rng, chunks: &[Chunk]) -> Vec<u8> {
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    for chunk in chunks {
        let len = (chunk.data.len() as u32).to_be_bytes();
        let mut crc = crc32(&[&chunk.kind, &chunk.data]).to_be_bytes();
        if rng.one_in(20) {
            crc[0] ^= 0x55;
        }
        out.extend_from_slice(&len);
        out.extend_from_slice(&chunk.kind);
        out.extend_from_slice(&chunk.data);
        out.extend_from_slice(&crc);
    }
    out
}

/// Changes one chunk of a PNG: its data, its type, its order, or a new or missing chunk.
/// The result is again a PNG with correct CRCs. A file that is not a PNG gets byte changes.
pub fn mutate_png(rng: &mut Rng, png: &mut Vec<u8>, donor: &[u8]) {
    let Some(mut chunks) = png_chunks(png) else {
        mutate_bytes(rng, png, donor);
        return;
    };
    if chunks.is_empty() {
        mutate_bytes(rng, png, donor);
        return;
    }
    let i = rng.below(chunks.len());
    match rng.below(6) {
        0 | 1 => {
            let mut data = std::mem::take(&mut chunks[i].data);
            mutate_bytes(rng, &mut data, donor);
            chunks[i].data = data;
        }
        2 => {
            chunks[i].kind = *rng.pick(&[
                *b"IDAT", *b"tEXt", *b"zTXt", *b"iTXt", *b"eXIf", *b"IHDR", *b"PLTE", *b"tRNS",
                *b"gAMA", *b"cHRM",
            ]);
        }
        3 => {
            let dup = Chunk {
                kind: chunks[i].kind,
                data: chunks[i].data.clone(),
            };
            chunks.insert(i, dup);
        }
        4 => {
            chunks.remove(i);
        }
        _ => {
            // A text chunk with data that is random, or that is only a keyword.
            let len = rng.below(2048);
            let body = rng.bytes(len);
            let mut data = b"Comment\0".to_vec();
            data.extend_from_slice(&body);
            chunks.insert(
                i,
                Chunk {
                    kind: *b"zTXt",
                    data,
                },
            );
        }
    }
    *png = png_bytes(rng, &chunks);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_png_check_value() {
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
    }

    #[test]
    fn cases_are_the_same_every_time() {
        let mut a = Rng::for_case(7, 3);
        let mut b = Rng::for_case(7, 3);
        let mut c = Rng::for_case(7, 4);
        assert_eq!(a.next(), b.next());
        assert_ne!(Rng::for_case(7, 3).next(), c.next());
    }

    #[test]
    fn mutated_bytes_stay_within_the_size_limit() {
        let mut rng = Rng::new(1);
        for _ in 0..200 {
            let mut data = rng.bytes(1000);
            let donor = rng.bytes(1000);
            mutate_bytes(&mut rng, &mut data, &donor);
            assert!(data.len() <= MAX_MUTANT * 2);
        }
    }

    #[test]
    fn a_png_round_trips_through_chunks() {
        let chunks = vec![
            Chunk {
                kind: *b"IHDR",
                data: vec![0; 13],
            },
            Chunk {
                kind: *b"IEND",
                data: Vec::new(),
            },
        ];
        let mut rng = Rng::new(0);
        let mut png = png_bytes(&mut rng, &chunks);
        // A bad CRC is possible in a case, but the first chunk is checked by its data.
        let back = png_chunks(&png).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].data, vec![0; 13]);
        mutate_png(&mut rng, &mut png, &[]);
        assert!(png_chunks(&png).is_some());
    }
}
