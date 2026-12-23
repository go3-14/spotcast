//! OCR benchmark for one ONNX candidate: reads every picture of one set and writes one JSON
//! line per picture with the text and the seconds it took, then a summary line with the
//! peak memory of this process. Scoring happens in `eval/score_ocr.py`, so the candidates
//! (this and Tesseract) are scored the same way.
//!
//! Subcommands, one model and one set per process:
//!   ensure  --model M --models DIR            download (if needed) and verify the model's files
//!   run     --model M --models DIR --set S --data DIR --out FILE [--threads 4]
//!
//! `--data DIR` holds `S/manifest.json`, whose "pictures" array has {"id", "file", ...}
//! entries; `file` is relative to `DIR/S`. The other fields, such as "truth", are for the scorer. Models: tiny, small. `eval/run_ocr_benchmark.sh` runs everything.

use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use serde_json::{Value, json};
use spotcast_models::{ModelStore, OcrModel, OcrReader, decode_photo};

type Res<T> = Result<T, Box<dyn Error>>;

const USAGE: &str = "usage: ocr_benchmark ensure|run [--flag value ...]
  ensure --model M --models DIR
  run    --model M --models DIR --set S --data DIR --out FILE [--threads 4]
models: tiny, small";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    let flags = Flags::parse(rest)?;
    let model = parse_model(flags.get("model")?)?;
    let store = ModelStore::at(flags.get("models")?);
    match cmd.as_str() {
        "ensure" => {
            let files = store.ensure_ocr(model, &mut |_| {})?;
            println!("{model}: {}", files.det.display());
            Ok(())
        }
        "run" => {
            let set = flags.get("set")?;
            let data = PathBuf::from(flags.get("data")?);
            let out = PathBuf::from(flags.get("out")?);
            let threads: usize = flags.get_or("threads", "4").parse()?;
            run_set(&store, model, set, &data, &out, threads)
        }
        other => Err(format!("unknown command {other:?}\n{USAGE}").into()),
    }
}

fn parse_model(name: &str) -> Res<OcrModel> {
    match name {
        "tiny" => Ok(OcrModel::PpOcrV6Tiny),
        "small" => Ok(OcrModel::PpOcrV6Small),
        _ => Err(format!("unknown model {name:?} (expected tiny or small)").into()),
    }
}

/// `--name value` pairs. Every flag needs a value.
struct Flags(Vec<(String, String)>);

impl Flags {
    fn parse(args: &[String]) -> Res<Self> {
        let mut pairs = Vec::new();
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let name = flag
                .strip_prefix("--")
                .ok_or_else(|| format!("expected a --flag, found {flag:?}"))?;
            let value = it.next().ok_or_else(|| format!("--{name} needs a value"))?;
            pairs.push((name.to_string(), value.clone()));
        }
        Ok(Self(pairs))
    }

    fn get(&self, name: &str) -> Res<&str> {
        self.get_opt(name)
            .ok_or_else(|| format!("missing --{name}").into())
    }

    fn get_or<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        self.get_opt(name).unwrap_or(default)
    }

    fn get_opt(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

fn run_set(
    store: &ModelStore,
    model: OcrModel,
    set: &str,
    data: &Path,
    out: &Path,
    threads: usize,
) -> Res<()> {
    let set_dir = data.join(set);
    let doc: Value = serde_json::from_slice(&fs::read(set_dir.join("manifest.json"))?)?;
    let manifest = doc["pictures"]
        .as_array()
        .ok_or("the manifest has no pictures list")?;

    let files = store
        .installed_ocr(model)
        .ok_or("the model is not on disk; run `ensure` first")?;
    let loaded = Instant::now();
    let mut reader = OcrReader::load(&files, threads)?;
    let load_seconds = loaded.elapsed().as_secs_f64();

    let mut writer = BufWriter::new(File::create(out)?);
    for entry in manifest {
        let id = entry["id"].as_str().ok_or("manifest entry without an id")?;
        let file = entry["file"]
            .as_str()
            .ok_or("manifest entry without a file")?;
        let picture = decode_photo(&set_dir.join(file))?;
        let started = Instant::now();
        let text = reader.read(&picture.image)?;
        let seconds = started.elapsed().as_secs_f64();
        // Current resident memory after each picture, to see whether it keeps growing.
        let line =
            json!({"id": id, "seconds": seconds, "text": text, "rss_kib": status_kib("VmRSS:")});
        writeln!(writer, "{line}")?;
    }
    // Written last so that a crash leaves no summary and the scorer can tell the run failed.
    let summary = json!({
        "summary": true,
        "model": model.to_string(),
        "set": set,
        "threads": threads,
        "pictures": manifest.len(),
        "load_seconds": load_seconds,
        "peak_kib": status_kib("VmHWM:"),
    });
    writeln!(writer, "{summary}")?;
    writer.flush()?;
    Ok(())
}

/// A memory line of /proc/self/status in KiB (VmHWM for the peak, VmRSS for now), or 0
/// where /proc does not exist.
fn status_kib(key: &str) -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key).map(str::to_string))
        })
        .and_then(|v| v.split_whitespace().next().and_then(|n| n.parse().ok()))
        .unwrap_or(0)
}
