//! Photo-search benchmark: CLIP ViT-B/32 against SigLIP2 B/16, each at full and int8
//! precision, on "find the photo for this description" queries.
//!
//! Subcommands. Run each with `--release`, one model and precision per process:
//!   images        embed every photo and save the vectors
//!   texts         embed every query and save the vectors
//!   score         compare the saved vectors: recall, median rank, intervals
//!   time-images   time decode, preprocess and inference over a sample of photos
//!   time-texts    time query embedding and a 1,000-vector comparison
//!   time-batches  time inference per photo at several batch sizes
//!
//! `eval/run_benchmark.sh` runs them in order.

use std::collections::HashMap;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spotcast_models::{
    Embedding, ImageEncoder, ModelStore, PhotoModel, Precision, RgbImage, TextEncoder,
    decode_photo, preprocess_image,
};

type Res<T> = Result<T, Box<dyn Error>>;

const USAGE: &str =
    "usage: photo_benchmark <images|texts|score|time-images|time-texts> [--flag value]...
  images       --model M --precision P --photos DIR --out DIR
  texts        --model M --precision P --queries FILE --out DIR
  score        --out DIR
  time-images  --model M --precision P --photos DIR [--limit N]
  time-texts   --model M --precision P --queries FILE [--limit N]";

/// Threads given to ONNX Runtime for the main measurements.
const THREADS: usize = 8;
/// Pictures decoded and embedded together; also the batch size for timing.
const BATCH: usize = 16;
const RESAMPLES: usize = 2000;
/// Fixed so the bootstrap intervals reproduce exactly.
const SEED: u64 = 20_260_312;
const TIMING_PHOTOS: usize = 100;
const TIMING_QUERIES: usize = 200;
const SCAN_VECTORS: usize = 1000;
const MODELS: [PhotoModel; 2] = [PhotoModel::ClipVitB32, PhotoModel::Siglip2B16];
const PRECISIONS: [Precision; 2] = [Precision::Full, Precision::Int8];

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Res<()> {
    let mut argv = std::env::args().skip(1);
    let cmd = argv.next().ok_or(USAGE)?;
    let args = Args::parse(argv)?;
    match cmd.as_str() {
        "images" => cmd_images(&args),
        "texts" => cmd_texts(&args),
        "score" => cmd_score(&args),
        "time-images" => cmd_time_images(&args),
        "time-texts" => cmd_time_texts(&args),
        "time-batches" => cmd_time_batches(&args),
        other => Err(format!("unknown command {other:?}\n{USAGE}").into()),
    }
}

// ---------------------------------------------------------------------------
// Arguments and small helpers
// ---------------------------------------------------------------------------

struct Args(HashMap<String, String>);

impl Args {
    fn parse(mut items: impl Iterator<Item = String>) -> Res<Self> {
        let mut map = HashMap::new();
        while let Some(flag) = items.next() {
            let key = flag
                .strip_prefix("--")
                .ok_or_else(|| format!("expected a --flag, got {flag:?}"))?;
            let value = items
                .next()
                .ok_or_else(|| format!("--{key} needs a value"))?;
            map.insert(key.to_string(), value);
        }
        Ok(Self(map))
    }

    fn get(&self, key: &str) -> Res<&str> {
        self.0
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("missing --{key}").into())
    }

    fn get_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.0.get(key).map_or(default, String::as_str)
    }

    fn limit(&self, default: usize) -> Res<usize> {
        match self.0.get("limit") {
            Some(v) => Ok(v.parse()?),
            None => Ok(default),
        }
    }

    fn model(&self) -> Res<PhotoModel> {
        Ok(self.get("model")?.parse()?)
    }

    fn precision(&self) -> Res<Precision> {
        Ok(self.get("precision")?.parse()?)
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// `n` indices spread evenly over `0..len`, starting at 0.
fn spaced_indices(len: usize, n: usize) -> Vec<usize> {
    let n = n.min(len);
    (0..n).map(|i| i * len / n).collect()
}

/// Lists the regular files in `dir`, sorted by name.
fn list_photos(dir: &Path) -> Res<Vec<String>> {
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot read the photo folder: {e}"))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    if names.is_empty() {
        return Err("the photo folder holds no files".into());
    }
    Ok(names)
}

/// Decodes one photo. The error text has the folder path replaced by the file name,
/// so no home or data folder path ends up in the results.
fn decode_named(dir: &Path, name: &str) -> Result<RgbImage, String> {
    let full = dir.join(name);
    decode_photo(&full)
        .map(|decoded| decoded.image)
        .map_err(|e| e.to_string().replace(&full.display().to_string(), name))
}

/// Reads `(image file name, query text)` rows from the queries JSON.
fn load_queries(path: &Path) -> Res<Vec<(String, String)>> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read the queries file: {e}"))?;
    let v: Value = serde_json::from_str(&text)?;
    let rows = v.as_array().ok_or("the queries file must be a JSON list")?;
    rows.iter()
        .map(|item| -> Res<(String, String)> {
            let image = item["image"]
                .as_str()
                .ok_or("each query needs an \"image\" string")?;
            let query = item["query"]
                .as_str()
                .ok_or("each query needs a \"query\" string")?;
            Ok((image.to_string(), query.to_string()))
        })
        .collect()
}

fn write_vectors(path: &Path, vectors: &[f32]) -> Res<()> {
    let bytes: Vec<u8> = vectors.iter().flat_map(|v| v.to_le_bytes()).collect();
    fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

fn read_vectors(path: &Path, dim: usize) -> Res<Vec<f32>> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if dim == 0 || !bytes.len().is_multiple_of(4) || !(bytes.len() / 4).is_multiple_of(dim) {
        return Err(format!(
            "{} does not hold whole vectors of length {dim}",
            path.display()
        )
        .into());
    }
    let (quads, _) = bytes.as_chunks::<4>();
    Ok(quads.iter().map(|c| f32::from_le_bytes(*c)).collect())
}

fn read_json(path: &Path) -> Res<Value> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(serde_json::from_str(&text)?)
}

fn json_usize(v: &Value, key: &str) -> Res<usize> {
    let n = v[key]
        .as_u64()
        .ok_or_else(|| format!("missing number {key:?}"))?;
    Ok(n as usize)
}

fn string_list(v: &Value, key: &str) -> Res<Vec<String>> {
    let items = v[key]
        .as_array()
        .ok_or_else(|| format!("missing list {key:?}"))?;
    items
        .iter()
        .map(|x| -> Res<String> {
            Ok(x.as_str()
                .ok_or_else(|| format!("{key:?} holds a non-string"))?
                .to_string())
        })
        .collect()
}

/// Resident and peak memory from /proc/self/status, in MiB.
fn status_mib(field: &str) -> Value {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix(field).map(str::to_string))
        })
        .and_then(|rest| {
            rest.split_whitespace()
                .next()
                .and_then(|n| n.parse::<f64>().ok())
        })
        .map_or_else(|| json!("not measured"), |kb| json!(kb / 1024.0))
}

fn memory_json() -> Value {
    json!({
        "vm_rss_mib": status_mib("VmRSS:"),
        "vm_hwm_mib_peak_so_far": status_mib("VmHWM:"),
    })
}

/// Median and 95th percentile (nearest rank) of timings in milliseconds.
fn summarize(mut v: Vec<f64>) -> Res<Value> {
    if v.is_empty() {
        return Err("no timings were recorded".into());
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    let median = if !n.is_multiple_of(2) {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    let p95 = v[((0.95 * n as f64).ceil() as usize).clamp(1, n) - 1];
    Ok(json!({"median_ms": median, "p95_ms": p95, "n": n}))
}

/// Deterministic pseudo-random numbers (SplitMix64).
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn unit_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    }
}

// ---------------------------------------------------------------------------
// Accuracy: embedding and saving
// ---------------------------------------------------------------------------

fn cmd_images(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let photos = PathBuf::from(args.get("photos")?);
    let out = PathBuf::from(args.get("out")?);
    fs::create_dir_all(&out)?;
    let names = list_photos(&photos)?;

    let files = ModelStore::default_location()?.ensure_image(model, precision, &mut |_| {})?;
    let model_bytes = fs::metadata(&files.onnx)?.len();
    let mut encoder = ImageEncoder::load(&files, THREADS)?;
    let dim = encoder.dim();

    let mut vectors = Vec::with_capacity(names.len() * dim);
    let mut indexed = Vec::with_capacity(names.len());
    let mut failed = Vec::new();
    // One batch of pictures is in memory at a time.
    for chunk in names.chunks(BATCH) {
        let mut pictures = Vec::with_capacity(chunk.len());
        let mut kept = Vec::with_capacity(chunk.len());
        for name in chunk {
            match decode_named(&photos, name) {
                Ok(img) => {
                    pictures.push(img);
                    kept.push(name.clone());
                }
                Err(msg) => {
                    eprintln!("decode failed, counted as a miss: {name}: {msg}");
                    failed.push(json!({"file": name, "error": msg}));
                }
            }
        }
        if pictures.is_empty() {
            continue;
        }
        for emb in encoder.embed(&pictures)? {
            vectors.extend_from_slice(emb.as_slice());
        }
        indexed.extend(kept);
    }
    if vectors.len() != indexed.len() * dim {
        return Err("internal error: vector count does not match file names".into());
    }

    let stem = format!("{model}-{precision}");
    write_vectors(&out.join(format!("{stem}-images.f32")), &vectors)?;
    let meta = json!({
        "model": model.to_string(),
        "precision": precision.to_string(),
        "dim": dim,
        "model_bytes": model_bytes,
        "photos": names.len(),
        "names": indexed,
        "failed": failed,
    });
    fs::write(
        out.join(format!("{stem}-images.json")),
        serde_json::to_string_pretty(&meta)?,
    )?;
    println!(
        "{stem}: {} photos embedded (dim {dim}), {} failed to decode",
        indexed.len(),
        failed.len()
    );
    Ok(())
}

fn cmd_texts(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let rows = load_queries(&PathBuf::from(args.get("queries")?))?;
    let out = PathBuf::from(args.get("out")?);
    fs::create_dir_all(&out)?;

    let files = ModelStore::default_location()?.ensure_text(model, precision, &mut |_| {})?;
    let model_bytes = fs::metadata(&files.onnx)?.len();
    let mut encoder = TextEncoder::load(&files, THREADS)?;
    let dim = encoder.dim();

    let mut vectors = Vec::with_capacity(rows.len() * dim);
    for (_, query) in &rows {
        vectors.extend_from_slice(encoder.embed(query)?.as_slice());
    }

    let stem = format!("{model}-{precision}");
    write_vectors(&out.join(format!("{stem}-texts.f32")), &vectors)?;
    let meta = json!({
        "model": model.to_string(),
        "precision": precision.to_string(),
        "dim": dim,
        "model_bytes": model_bytes,
        "queries": rows.iter().map(|(image, query)| json!({"image": image, "query": query})).collect::<Vec<_>>(),
    });
    fs::write(
        out.join(format!("{stem}-texts.json")),
        serde_json::to_string_pretty(&meta)?,
    )?;
    println!("{stem}: {} queries embedded (dim {dim})", rows.len());
    Ok(())
}

// ---------------------------------------------------------------------------
// Accuracy: ranks, recall and intervals
// ---------------------------------------------------------------------------

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Rank of the correct photo: 1 plus every other photo scoring at least as high.
/// Ties count against the query, so a tie never flatters a result.
fn rank_of(scores: &[f32], correct: usize) -> usize {
    let s = scores[correct];
    scores.iter().filter(|&&x| x >= s).count()
}

/// Share of queries whose correct photo ranks within the first `k`.
fn recall_at(ranks: &[usize], k: usize) -> f64 {
    ranks.iter().filter(|&&r| r <= k).count() as f64 / ranks.len() as f64
}

/// Median rank. A query whose photo is missing counts as infinitely far away.
fn median_rank(ranks: &[usize]) -> f64 {
    let mut v = ranks.to_vec();
    v.sort_unstable();
    let at = |i: usize| {
        if v[i] == usize::MAX {
            f64::INFINITY
        } else {
            v[i] as f64
        }
    };
    let n = v.len();
    if !n.is_multiple_of(2) {
        at(n / 2)
    } else {
        (at(n / 2 - 1) + at(n / 2)) / 2.0
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx]
}

/// 95% percentile bootstrap over queries. With `b`, the interval is for the mean
/// of `a - b`, resampling the same queries for both. The seed is fixed, so every
/// call draws the same resamples.
fn bootstrap_ci(a: &[f64], b: Option<&[f64]>) -> (f64, f64) {
    let n = a.len();
    let mut rng = Rng(SEED);
    let mut stats: Vec<f64> = (0..RESAMPLES)
        .map(|_| {
            let (mut sa, mut sb) = (0.0, 0.0);
            for _ in 0..n {
                let i = rng.below(n);
                sa += a[i];
                if let Some(b) = b {
                    sb += b[i];
                }
            }
            (sa - sb) / n as f64
        })
        .collect();
    stats.sort_by(f64::total_cmp);
    (percentile(&stats, 0.025), percentile(&stats, 0.975))
}

struct ImageSet {
    names: Vec<String>,
    dim: usize,
    vectors: Vec<f32>,
    failed: usize,
    bytes: u64,
}

struct TextSet {
    queries: Vec<(String, String)>,
    dim: usize,
    vectors: Vec<f32>,
    bytes: u64,
}

fn load_images(out: &Path, model: PhotoModel, precision: Precision) -> Res<ImageSet> {
    let stem = format!("{model}-{precision}");
    let meta = read_json(&out.join(format!("{stem}-images.json")))?;
    let dim = json_usize(&meta, "dim")?;
    let names = string_list(&meta, "names")?;
    let vectors = read_vectors(&out.join(format!("{stem}-images.f32")), dim)?;
    if vectors.len() != names.len() * dim {
        return Err(format!("{stem}: vector file and name list disagree").into());
    }
    Ok(ImageSet {
        names,
        dim,
        vectors,
        failed: meta["failed"].as_array().map_or(0, Vec::len),
        bytes: meta["model_bytes"].as_u64().unwrap_or(0),
    })
}

fn load_texts(out: &Path, model: PhotoModel, precision: Precision) -> Res<TextSet> {
    let stem = format!("{model}-{precision}");
    let meta = read_json(&out.join(format!("{stem}-texts.json")))?;
    let dim = json_usize(&meta, "dim")?;
    let rows = meta["queries"]
        .as_array()
        .ok_or_else(|| format!("{stem}: missing queries"))?
        .iter()
        .map(|item| -> Res<(String, String)> {
            let image = item["image"].as_str().ok_or("query row without image")?;
            let query = item["query"].as_str().ok_or("query row without text")?;
            Ok((image.to_string(), query.to_string()))
        })
        .collect::<Res<Vec<_>>>()?;
    let vectors = read_vectors(&out.join(format!("{stem}-texts.f32")), dim)?;
    if vectors.len() != rows.len() * dim {
        return Err(format!("{stem}: vector file and query list disagree").into());
    }
    Ok(TextSet {
        queries: rows,
        dim,
        vectors,
        bytes: meta["model_bytes"].as_u64().unwrap_or(0),
    })
}

/// The rank of each query's correct photo. A query whose photo is not in the index
/// (it failed to decode) gets `usize::MAX`. Such photos are left out of the
/// candidates, so they cannot be the top answer for another query either.
fn ranks_for(img: &ImageSet, txt: &TextSet) -> Vec<usize> {
    let column: HashMap<&str, usize> = img
        .names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    txt.queries
        .iter()
        .enumerate()
        .map(|(qi, (image, _))| {
            let Some(&correct) = column.get(image.as_str()) else {
                return usize::MAX;
            };
            let q = &txt.vectors[qi * txt.dim..(qi + 1) * txt.dim];
            let scores: Vec<f32> = img
                .vectors
                .chunks_exact(img.dim)
                .map(|v| dot(q, v))
                .collect();
            rank_of(&scores, correct)
        })
        .collect()
}

struct Combo {
    model: PhotoModel,
    image: Precision,
    text: Precision,
    dim: usize,
    indexed: usize,
    failed: usize,
    image_bytes: u64,
    text_bytes: u64,
    ranks: Vec<usize>,
}

impl Combo {
    fn hits10(&self) -> Vec<f64> {
        self.ranks
            .iter()
            .map(|&r| if r <= 10 { 1.0 } else { 0.0 })
            .collect()
    }
}

fn find(combos: &[Combo], model: PhotoModel, image: Precision, text: Precision) -> &Combo {
    combos
        .iter()
        .find(|c| c.model == model && c.image == image && c.text == text)
        .expect("every combination is scored")
}

/// Top three photos for a query, best first. Ties go to the lower index.
fn top_three(scores: &[f32]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
    order.truncate(3);
    order
}

fn sample_queries(img: &ImageSet, txt: &TextSet, model: PhotoModel) -> Vec<Value> {
    spaced_indices(txt.queries.len(), 5)
        .into_iter()
        .map(|qi| {
            let (image, query) = &txt.queries[qi];
            let q = &txt.vectors[qi * txt.dim..(qi + 1) * txt.dim];
            let scores: Vec<f32> = img
                .vectors
                .chunks_exact(img.dim)
                .map(|v| dot(q, v))
                .collect();
            let correct = img.names.iter().position(|n| n == image);
            let top: Vec<Value> = top_three(&scores)
                .into_iter()
                .map(|i| json!({"file": img.names[i], "score": scores[i]}))
                .collect();
            json!({
                "model": model.to_string(),
                "query": query,
                "correct_file": image,
                "correct_score": correct.map(|i| scores[i]),
                "top_3": top,
            })
        })
        .collect()
}

fn cmd_score(args: &Args) -> Res<()> {
    let out = PathBuf::from(args.get("out")?);

    let mut images = HashMap::new();
    let mut texts = HashMap::new();
    for model in MODELS {
        for precision in PRECISIONS {
            images.insert((model, precision), load_images(&out, model, precision)?);
            texts.insert((model, precision), load_texts(&out, model, precision)?);
        }
    }

    let reference = &texts[&(MODELS[0], Precision::Full)].queries;
    if texts.values().any(|t| t.queries != *reference) {
        return Err(
            "the query sets differ between runs; re-run texts with one queries file".into(),
        );
    }
    let n_queries = reference.len();

    let mut combos = Vec::new();
    for model in MODELS {
        for image in PRECISIONS {
            for text in PRECISIONS {
                let img = &images[&(model, image)];
                let txt = &texts[&(model, text)];
                if img.dim != txt.dim {
                    return Err(format!("{model}: photo and query vectors differ in length").into());
                }
                combos.push(Combo {
                    model,
                    image,
                    text,
                    dim: img.dim,
                    indexed: img.names.len(),
                    failed: img.failed,
                    image_bytes: img.bytes,
                    text_bytes: txt.bytes,
                    ranks: ranks_for(img, txt),
                });
            }
        }
    }

    // Paired differences: the same queries are resampled for both sides.
    let mut paired = Vec::new();
    let mut add_pair = |name: String, a: &Combo, b: &Combo| {
        let (ha, hb) = (a.hits10(), b.hits10());
        let diff = recall_at(&a.ranks, 10) - recall_at(&b.ranks, 10);
        let (lo, hi) = bootstrap_ci(&ha, Some(hb.as_slice()));
        paired.push((name, diff, lo, hi));
    };
    let full = Precision::Full;
    let int8 = Precision::Int8;
    let (clip, sig) = (PhotoModel::ClipVitB32, PhotoModel::Siglip2B16);
    add_pair(
        "SigLIP2 minus CLIP, full photo and full query".into(),
        find(&combos, sig, full, full),
        find(&combos, clip, full, full),
    );
    add_pair(
        "SigLIP2 full photo and int8 query minus CLIP full photo and full query".into(),
        find(&combos, sig, full, int8),
        find(&combos, clip, full, full),
    );
    add_pair(
        "SigLIP2 minus CLIP, int8 photo and int8 query".into(),
        find(&combos, sig, int8, int8),
        find(&combos, clip, int8, int8),
    );
    for model in MODELS {
        add_pair(
            format!("{model}: int8 minus full (both int8 and full)"),
            find(&combos, model, int8, int8),
            find(&combos, model, full, full),
        );
        add_pair(
            format!("{model}: int8 minus full (photo only, extra)"),
            find(&combos, model, int8, full),
            find(&combos, model, full, full),
        );
        add_pair(
            format!("{model}: int8 minus full (query only, extra)"),
            find(&combos, model, full, int8),
            find(&combos, model, full, full),
        );
    }

    let ff_clip = find(&combos, clip, full, full);
    let ff_sig = find(&combos, sig, full, full);
    if recall_at(&ff_clip.ranks, 10) < 0.5 || recall_at(&ff_sig.ranks, 10) < 0.5 {
        eprintln!("WARNING: full/full recall@10 is below 50%; investigate before reporting.");
    }

    let samples = [
        sample_queries(&images[&(clip, full)], &texts[&(clip, full)], clip),
        sample_queries(&images[&(sig, full)], &texts[&(sig, full)], sig),
    ]
    .concat();

    let combo_json: Vec<Value> = combos
        .iter()
        .map(|c| {
            let (lo, hi) = bootstrap_ci(&c.hits10(), None);
            json!({
                "model": c.model.to_string(),
                "photo_precision": c.image.to_string(),
                "query_precision": c.text.to_string(),
                "dim": c.dim,
                "indexed_photos": c.indexed,
                "decode_failures": c.failed,
                "recall_at_1": recall_at(&c.ranks, 1),
                "recall_at_5": recall_at(&c.ranks, 5),
                "recall_at_10": recall_at(&c.ranks, 10),
                "recall_at_10_ci95": [lo, hi],
                "median_rank": num(median_rank(&c.ranks)),
                "misses": c.ranks.iter().filter(|&&r| r == usize::MAX).count(),
                "photo_model_bytes": c.image_bytes,
                "query_model_bytes": c.text_bytes,
            })
        })
        .collect();
    let paired_json: Vec<Value> = paired
        .iter()
        .map(|(name, diff, lo, hi)| {
            json!({"comparison": name, "recall_at_10_difference": diff, "ci95": [lo, hi]})
        })
        .collect();
    let results = json!({
        "queries": n_queries,
        "chance_recall_at_10": 10.0 / images[&(clip, full)].names.len() as f64,
        "bootstrap": {"resamples": RESAMPLES, "seed": SEED, "interval": "95% percentile"},
        "rank_rule": "1 + photos scoring strictly higher + tied photos; a missing photo ranks infinitely low",
        "combinations": combo_json,
        "paired_recall_at_10": paired_json,
        "samples": samples,
    });
    fs::write(
        out.join("results.json"),
        serde_json::to_string_pretty(&results)?,
    )?;

    let md = markdown(&combos, &paired, &results["samples"]);
    fs::write(out.join("results.md"), &md)?;
    print!("{md}");
    Ok(())
}

fn num(x: f64) -> Value {
    if x.is_finite() {
        json!(x)
    } else {
        json!("inf")
    }
}

fn markdown(combos: &[Combo], paired: &[(String, f64, f64, f64)], samples: &Value) -> String {
    let mut md = String::new();
    let n = combos.first().map_or(0, |c| c.ranks.len());
    let _ = writeln!(md, "# Photo search benchmark\n");
    let _ = writeln!(
        md,
        "{n} queries. Chance recall@10 is {:.1}%. Intervals are 95% bootstrap ({RESAMPLES} resamples, seed {SEED}).\n",
        100.0 * 10.0 / combos.first().map_or(1, |c| c.indexed) as f64
    );
    let _ = writeln!(
        md,
        "| Model | Photo | Query | Recall@1 | Recall@5 | Recall@10 (95% CI) | Median rank | Misses |"
    );
    let _ = writeln!(md, "|---|---|---|---|---|---|---|---|");
    for c in combos {
        let (lo, hi) = bootstrap_ci(&c.hits10(), None);
        let median = median_rank(&c.ranks);
        let median = if median.is_finite() {
            format!("{median:.1}")
        } else {
            "inf".to_string()
        };
        let misses = c.ranks.iter().filter(|&&r| r == usize::MAX).count();
        let _ = writeln!(
            md,
            "| {} | {} | {} | {:.3} | {:.3} | {:.3} [{lo:.3}, {hi:.3}] | {median} | {misses} |",
            c.model,
            c.image,
            c.text,
            recall_at(&c.ranks, 1),
            recall_at(&c.ranks, 5),
            recall_at(&c.ranks, 10),
        );
    }
    let _ = writeln!(md, "\n## Paired difference in Recall@10 (points, 95% CI)\n");
    let _ = writeln!(md, "| Comparison | Difference | 95% CI |");
    let _ = writeln!(md, "|---|---|---|");
    for (name, diff, lo, hi) in paired {
        let _ = writeln!(
            md,
            "| {name} | {:+.1} | [{:+.1}, {:+.1}] |",
            diff * 100.0,
            lo * 100.0,
            hi * 100.0
        );
    }
    let _ = writeln!(md, "\n## Sample queries (full photo, full query)\n");
    for s in samples.as_array().map(Vec::as_slice).unwrap_or_default() {
        let correct = s["correct_score"]
            .as_f64()
            .map_or("not indexed".to_string(), |v| format!("{v:.4}"));
        let _ = writeln!(
            md,
            "- {}: \"{}\"; correct `{}` scores {correct}",
            s["model"].as_str().unwrap_or(""),
            s["query"].as_str().unwrap_or(""),
            s["correct_file"].as_str().unwrap_or(""),
        );
        for t in s["top_3"].as_array().map(Vec::as_slice).unwrap_or_default() {
            let _ = writeln!(
                md,
                "    - `{}` {:.4}",
                t["file"].as_str().unwrap_or(""),
                t["score"].as_f64().unwrap_or(0.0)
            );
        }
    }
    md
}

// ---------------------------------------------------------------------------
// Timing (not part of the accuracy run)
// ---------------------------------------------------------------------------

fn cmd_time_images(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let photos = PathBuf::from(args.get("photos")?);
    let limit = args.limit(TIMING_PHOTOS)?;
    let all = list_photos(&photos)?;
    let sample: Vec<String> = spaced_indices(all.len(), limit)
        .into_iter()
        .map(|i| all[i].clone())
        .collect();

    let files = ModelStore::default_location()?.ensure_image(model, precision, &mut |_| {})?;
    let started = Instant::now();
    let mut encoder = ImageEncoder::load(&files, THREADS)?;
    let load_ms = ms(started.elapsed());
    let mem_after_load = memory_json();

    // Warm-up, not recorded.
    for name in sample.iter().take(3) {
        if let Ok(img) = decode_named(&photos, name) {
            black_box(encoder.embed(std::slice::from_ref(&img))?);
        }
    }

    let mut failures = Vec::new();

    // Batch size 1: one photo per inference call.
    let (mut dec1, mut pre1, mut inf1, mut tot1) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for name in &sample {
        let t = Instant::now();
        let img = match decode_named(&photos, name) {
            Ok(img) => img,
            Err(msg) => {
                failures.push(json!({"file": name, "error": msg}));
                continue;
            }
        };
        let decode = ms(t.elapsed());
        let t = Instant::now();
        black_box(preprocess_image(model, &img)?);
        let pre = ms(t.elapsed());
        // embed() preprocesses internally, so inference is the rest of the call.
        let t = Instant::now();
        black_box(encoder.embed(std::slice::from_ref(&img))?);
        let total = ms(t.elapsed());
        dec1.push(decode);
        pre1.push(pre);
        tot1.push(total);
        inf1.push((total - pre).max(0.0));
    }

    // Batch size 16: per-photo decode and preprocess, per-batch inference divided by size.
    let (mut dec16, mut pre16, mut inf16, mut tot16) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for chunk in sample.chunks(BATCH) {
        let mut pictures = Vec::with_capacity(chunk.len());
        let mut pre_sum = 0.0;
        for name in chunk {
            let t = Instant::now();
            let img = match decode_named(&photos, name) {
                Ok(img) => img,
                Err(msg) => {
                    failures.push(json!({"file": name, "error": msg}));
                    continue;
                }
            };
            dec16.push(ms(t.elapsed()));
            let t = Instant::now();
            black_box(preprocess_image(model, &img)?);
            let pre = ms(t.elapsed());
            pre16.push(pre);
            pre_sum += pre;
            pictures.push(img);
        }
        if pictures.is_empty() {
            continue;
        }
        let n = pictures.len() as f64;
        let t = Instant::now();
        black_box(encoder.embed(&pictures)?);
        let total = ms(t.elapsed());
        inf16.push(((total - pre_sum) / n).max(0.0));
        tot16.push(total / n);
    }

    let report = json!({
        "command": "time-images",
        "model": model.to_string(),
        "precision": precision.to_string(),
        "threads": THREADS,
        "sample_photos": sample.len(),
        "sample_is_smoke_run": limit != TIMING_PHOTOS,
        "decode_failures": failures,
        "model_load_ms": load_ms,
        "memory_after_load": mem_after_load,
        "memory_at_end": memory_json(),
        "batch_1_per_photo": {
            "decode": summarize(dec1)?,
            "preprocess": summarize(pre1)?,
            "inference": summarize(inf1)?,
            "decode_preprocess_inference_total": summarize(tot1)?,
        },
        "batch_16_per_photo": {
            "decode": summarize(dec16)?,
            "preprocess": summarize(pre16)?,
            "inference_per_batch_divided_by_size": summarize(inf16)?,
            "total_per_batch_divided_by_size": summarize(tot16)?,
            "note": "inference and total are one value per batch, so their n is the batch count",
        },
        "notes": [
            "inference = embed() time minus preprocess_image() time, because the crate does not expose inference alone",
        ],
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn cmd_time_texts(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let rows = load_queries(&PathBuf::from(args.get("queries")?))?;
    let limit = args.limit(TIMING_QUERIES)?;
    let sample: Vec<&str> = spaced_indices(rows.len(), limit)
        .into_iter()
        .map(|i| rows[i].1.as_str())
        .collect();
    let files = ModelStore::default_location()?.ensure_text(model, precision, &mut |_| {})?;

    let mut runs = Vec::new();
    for threads in [THREADS, 4] {
        let started = Instant::now();
        let mut encoder = TextEncoder::load(&files, threads)?;
        let load_ms = ms(started.elapsed());
        let mem_after_load = memory_json();

        for q in sample.iter().take(3) {
            black_box(encoder.embed(q)?);
        }
        let mut times = Vec::with_capacity(sample.len());
        for q in &sample {
            let t = Instant::now();
            black_box(encoder.embed(q)?);
            times.push(ms(t.elapsed()));
        }
        let mut run = json!({
            "threads": threads,
            "model_load_ms": load_ms,
            "memory_after_load": mem_after_load,
            "per_query_embed": summarize(times)?,
        });
        if threads == THREADS {
            run["compare_one_query_with_1000_vectors"] = scan_timing(encoder.dim())?;
        }
        runs.push(run);
    }

    let report = json!({
        "command": "time-texts",
        "model": model.to_string(),
        "precision": precision.to_string(),
        "sample_queries": sample.len(),
        "sample_is_smoke_run": limit != TIMING_QUERIES,
        "runs": runs,
        "memory_at_end": memory_json(),
        "notes": [
            "the 1,000-vector comparison uses random unit-scale vectors of the model's length; a dot product's cost does not depend on the values",
        ],
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// Inference time per photo at each batch size, over the same sampled photos. The
/// photos are decoded and preprocessed once beforehand, so only inference is timed.
fn cmd_time_batches(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let photos = PathBuf::from(args.get("photos")?);
    let limit = args.limit(TIMING_PHOTOS)?;
    let sizes = args
        .get_or("sizes", "1,2,4,8,16")
        .split(',')
        .map(|s| s.trim().parse::<usize>())
        .collect::<Result<Vec<usize>, _>>()?;
    if sizes.is_empty() || sizes.contains(&0) {
        return Err("--sizes must be a list of batch sizes of at least 1".into());
    }
    const REPS: usize = 2;

    let all = list_photos(&photos)?;
    let sample: Vec<String> = spaced_indices(all.len(), limit)
        .into_iter()
        .map(|i| all[i].clone())
        .collect();
    let mut inputs: Vec<Vec<f32>> = Vec::with_capacity(sample.len());
    let mut failures = Vec::new();
    for name in &sample {
        match decode_named(&photos, name) {
            Ok(img) => inputs.push(preprocess_image(model, &img)?),
            Err(msg) => failures.push(json!({"file": name, "error": msg})),
        }
    }
    if inputs.is_empty() {
        return Err("no photo in the sample could be decoded".into());
    }

    let files = ModelStore::default_location()?.ensure_image(model, precision, &mut |_| {})?;
    let started = Instant::now();
    let mut encoder = ImageEncoder::load(&files, THREADS)?;
    let load_ms = ms(started.elapsed());
    let mem_after_load = memory_json();

    // Warm-up, not recorded.
    black_box(encoder.embed_preprocessed(&inputs[..inputs.len().min(BATCH)])?);

    let mut rows = Vec::new();
    for &size in &sizes {
        let mut per_photo = Vec::with_capacity(REPS);
        for _ in 0..REPS {
            let t = Instant::now();
            for chunk in inputs.chunks(size) {
                black_box(encoder.embed_preprocessed(chunk)?);
            }
            per_photo.push(ms(t.elapsed()) / inputs.len() as f64);
        }
        let mut sorted = per_photo.clone();
        sorted.sort_by(f64::total_cmp);
        let median = (sorted[0] + sorted[sorted.len() - 1]) / 2.0;
        rows.push(json!({
            "batch_size": size,
            "ms_per_photo_per_rep": per_photo,
            "ms_per_photo_median_of_reps": median,
        }));
    }

    let report = json!({
        "command": "time-batches",
        "model": model.to_string(),
        "precision": precision.to_string(),
        "threads": THREADS,
        "sample_photos": inputs.len(),
        "sample_is_smoke_run": limit != TIMING_PHOTOS,
        "decode_failures": failures,
        "reps": REPS,
        "model_load_ms": load_ms,
        "memory_after_load": mem_after_load,
        "memory_at_end": memory_json(),
        "batch_sizes": rows,
        "notes": [
            "decode and preprocess are excluded; each row is inference only, per photo, for the whole sample",
            "with two reps the median is the mean of the two per-photo times",
        ],
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// Time to compare one query with 1,000 vectors, using the crate's own similarity.
fn scan_timing(dim: usize) -> Res<Value> {
    let mut rng = Rng(SEED);
    let random_vec = |rng: &mut Rng| -> Res<Embedding> {
        let raw: Vec<f32> = (0..dim).map(|_| rng.unit_f32() + 1e-3).collect();
        Ok(Embedding::from_raw(raw)?)
    };
    let query = random_vec(&mut rng)?;
    let db: Vec<Embedding> = (0..SCAN_VECTORS)
        .map(|_| random_vec(&mut rng))
        .collect::<Res<_>>()?;
    let mut times = Vec::with_capacity(200);
    for _ in 0..200 {
        let t = Instant::now();
        let best = db
            .iter()
            .map(|v| query.similarity(v))
            .fold(f32::MIN, f32::max);
        black_box(best);
        times.push(ms(t.elapsed()));
    }
    summarize(times)
}

// ---------------------------------------------------------------------------
// Tests for the rank and recall logic
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: &[f32]) -> Vec<f32> {
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    }

    #[test]
    fn rank_without_ties() {
        assert_eq!(rank_of(&[0.1, 0.9, 0.5], 2), 2);
        assert_eq!(rank_of(&[0.1, 0.9, 0.5], 1), 1);
        assert_eq!(rank_of(&[0.1, 0.9, 0.5], 0), 3);
    }

    #[test]
    fn ties_count_against_the_query() {
        // Two photos tie for second place with the correct one: rank 3, not 2.
        assert_eq!(rank_of(&[0.5, 0.9, 0.5], 0), 3);
        // The tie is with the correct photo itself and one other: both count.
        assert_eq!(rank_of(&[0.7, 0.7], 1), 2);
        // Every photo identical: the correct one ranks last.
        assert_eq!(rank_of(&[0.3, 0.3, 0.3, 0.3], 2), 4);
    }

    #[test]
    fn hand_made_vectors() {
        let images = [
            unit(&[1.0, 0.0, 0.0]),
            unit(&[0.0, 1.0, 0.0]),
            unit(&[0.0, 0.0, 1.0]),
        ];
        let query = unit(&[0.0, 1.0, 0.0]);
        let scores: Vec<f32> = images.iter().map(|v| dot(&query, v)).collect();
        assert_eq!(rank_of(&scores, 1), 1);
        // Photos 0 and 2 both score 0, which ties with 0 as the correct answer.
        assert_eq!(rank_of(&scores, 0), 3);
    }

    #[test]
    fn recall_counts_missing_photos_as_misses() {
        let ranks = [1, 2, 5, 11, usize::MAX];
        assert!((recall_at(&ranks, 1) - 0.2).abs() < 1e-12);
        assert!((recall_at(&ranks, 5) - 0.6).abs() < 1e-12);
        // Rank 11 is outside the top ten, and the missing photo never counts.
        assert!((recall_at(&ranks, 10) - 0.6).abs() < 1e-12);
        assert!((recall_at(&ranks, 11) - 0.8).abs() < 1e-12);
    }

    #[test]
    fn median_rank_values() {
        assert_eq!(median_rank(&[1, 3, 2]), 2.0);
        assert_eq!(median_rank(&[1, 2, 3, 4]), 2.5);
        assert_eq!(median_rank(&[1, usize::MAX, usize::MAX]), f64::INFINITY);
    }

    #[test]
    fn bootstrap_of_constant_values_is_a_point() {
        let ones = vec![1.0; 50];
        assert_eq!(bootstrap_ci(&ones, None), (1.0, 1.0));
        assert_eq!(bootstrap_ci(&ones, Some(ones.as_slice())), (0.0, 0.0));
    }

    #[test]
    fn bootstrap_is_reproducible() {
        let a: Vec<f64> = (0..100).map(|i| f64::from(u8::from(i % 3 == 0))).collect();
        let b: Vec<f64> = (0..100).map(|i| f64::from(u8::from(i % 2 == 0))).collect();
        assert_eq!(
            bootstrap_ci(&a, Some(b.as_slice())),
            bootstrap_ci(&a, Some(b.as_slice()))
        );
    }

    #[test]
    fn top_three_breaks_ties_by_index() {
        assert_eq!(top_three(&[0.2, 0.9, 0.9, 0.1, 0.5]), vec![1, 2, 4]);
    }

    #[test]
    fn spaced_indices_cover_the_range() {
        assert_eq!(spaced_indices(10, 5), vec![0, 2, 4, 6, 8]);
        assert_eq!(spaced_indices(3, 10), vec![0, 1, 2]);
        assert!(spaced_indices(0, 5).is_empty());
    }
}
