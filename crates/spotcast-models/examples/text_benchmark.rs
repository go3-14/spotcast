//! Text-model benchmark: MiniLM-L6, bge-small-en and multilingual-e5-small, each at full and
//! int8 precision, on public search sets (SciFact, NFCorpus, XQuAD).
//!
//! Subcommands. Run each with `--release`, one model and precision per process:
//!   ensure   download (if needed) and verify one model's files
//!   quality  embed one set and save per-query nDCG@10 and Recall@10
//!   timing   load time, memory, passages per second per batch size, query latency
//!   consistency  cosine between a passage embedded alone and in a mixed-length batch
//!   summary  read the saved results: tables, intervals and the choice rule
//!
//! Passages are cut to 256 content tokens for every model. `eval/run_text_benchmark.sh`
//! runs everything in order.

use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::process::ExitCode;
use std::str::FromStr;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spotcast_models::{ModelStore, PassageEncoder, PassageModel, Precision, TextRole};

type Res<T> = Result<T, Box<dyn Error>>;

const USAGE: &str = "usage: text_benchmark ensure|quality|timing|summary [--flag value ...]
  ensure   --model M --precision P
  quality  --model M --precision P --set S --data DIR --out DIR
  timing   --model M --precision P --data DIR --out DIR
  summary  --out DIR
models: minilm, bge-small, e5-small; precisions: full, int8";

const THREADS: usize = 4;
/// Content tokens per passage, the same for every model.
const PASSAGE_TOKENS: usize = 256;
const MODELS: [&str; 3] = ["minilm", "bge-small", "e5-small"];
const PRECISIONS: [&str; 2] = ["full", "int8"];
const SETS: [&str; 7] = [
    "scifact", "nfcorpus", "xquad-en", "xquad-de", "xquad-es", "xquad-hi", "xquad-zh",
];
/// The sets behind the English score.
const ENGLISH: [&str; 3] = ["scifact", "nfcorpus", "xquad-en"];
const BATCHES: [usize; 4] = [1, 4, 8, 16];
const TIMING_PASSAGES: usize = 64;
const TIMING_RUNS: usize = 3;
const QUERY_TIMINGS: usize = 200;
const RESAMPLES: usize = 2000;
const SEED: u64 = 20_261_222;
/// The choice rule, fixed before any measurement.
const TIE_MARGIN: f64 = 0.02;
const FULL_VS_INT8_LIMIT: f64 = 0.02;
const E5_MIN_PASSAGES_PER_SECOND: f64 = 20.0;
const E5_MAX_PEAK_MIB: f64 = 400.0;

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
        "ensure" => cmd_ensure(&args),
        "quality" => cmd_quality(&args),
        "timing" => cmd_timing(&args),
        "consistency" => cmd_consistency(&args),
        "summary" => cmd_summary(&args),
        other => Err(format!("unknown command {other:?}\n{USAGE}").into()),
    }
}

// ---------------------------------------------------------------------------
// Arguments, data and small helpers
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

    fn model(&self) -> Res<PassageModel> {
        Ok(PassageModel::from_str(self.get("model")?)?)
    }

    fn precision(&self) -> Res<Precision> {
        Ok(Precision::from_str(self.get("precision")?)?)
    }
}

/// One search set: corpus documents, queries, and graded judgements per query.
struct Set {
    corpus: Vec<Doc>,
    queries: Vec<String>,
    /// For each query, the corpus index and grade (above zero) of every relevant document.
    qrels: Vec<Vec<(usize, f64)>>,
}

struct Doc {
    title: String,
    text: String,
}

fn read_json(path: &Path) -> Res<Value> {
    Ok(serde_json::from_str(&fs::read_to_string(path).map_err(
        |e| {
            format!(
                "cannot read {}: {e}; run eval/fetch_text_sets.py first",
                path.display()
            )
        },
    )?)?)
}

fn load_set(path: &Path) -> Res<Set> {
    let json = read_json(path)?;
    let mut corpus = Vec::new();
    let mut index = HashMap::new();
    for (i, d) in json["corpus"]
        .as_array()
        .ok_or("no corpus")?
        .iter()
        .enumerate()
    {
        let id = d["id"].as_str().ok_or("document without an id")?;
        index.insert(id.to_string(), i);
        corpus.push(Doc {
            title: d["title"].as_str().unwrap_or_default().to_string(),
            text: d["text"].as_str().unwrap_or_default().to_string(),
        });
    }
    let mut queries = Vec::new();
    let mut qrels = Vec::new();
    for q in json["queries"].as_array().ok_or("no queries")? {
        let id = q["id"].as_str().ok_or("query without an id")?;
        let judged = json["qrels"][id]
            .as_object()
            .ok_or("query without judgements")?;
        let mut relevant: Vec<(usize, f64)> = judged
            .iter()
            .filter_map(|(doc, grade)| Some((*index.get(doc)?, grade.as_f64()?)))
            .collect();
        relevant.sort_by_key(|(d, _)| *d);
        if relevant.is_empty() {
            return Err(format!("query {id} has no relevant document in the corpus").into());
        }
        queries.push(q["text"].as_str().unwrap_or_default().to_string());
        qrels.push(relevant);
    }
    Ok(Set {
        corpus,
        queries,
        qrels,
    })
}

/// Resident memory and peak resident memory of this process, in MiB, from /proc.
fn status_mib(field: &str) -> f64 {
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
        .map_or(f64::NAN, |kb| kb / 1024.0)
}

fn loadavg() -> String {
    fs::read_to_string("/proc/loadavg")
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|_| "unknown".to_string())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Corpus indices, best score first. Ties keep corpus order.
fn ranking(scores: &[f32]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
    order
}

/// nDCG@10 with linear gains (the grade is the gain, as in trec_eval) and Recall@10.
fn metrics(ranked: &[usize], relevant: &[(usize, f64)]) -> (f64, f64) {
    let gain = |doc: usize| {
        relevant
            .iter()
            .find(|(d, _)| *d == doc)
            .map_or(0.0, |(_, g)| *g)
    };
    let discount = |i: usize| ((i + 2) as f64).log2();
    let dcg: f64 = ranked
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, &d)| gain(d) / discount(i))
        .sum();
    let mut grades: Vec<f64> = relevant.iter().map(|(_, g)| *g).collect();
    grades.sort_by(|a, b| b.total_cmp(a));
    let ideal: f64 = grades
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, g)| g / discount(i))
        .sum();
    let found = ranked
        .iter()
        .take(10)
        .filter(|d| relevant.iter().any(|(r, _)| r == *d))
        .count();
    (dcg / ideal, found as f64 / relevant.len() as f64)
}

/// Median and 95th percentile (nearest rank), in the units of the input.
fn percentiles(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    let median = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    let p95 = v[((0.95 * n as f64).ceil() as usize).clamp(1, n) - 1];
    (median, p95)
}

/// Deterministic pseudo-random numbers (SplitMix64).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

/// Loads the model, from the default store unless SPOTCAST_MODELS_DIR says otherwise.
fn load_encoder(model: PassageModel, precision: Precision) -> Res<PassageEncoder> {
    let store = ModelStore::default_location()?;
    let files = store
        .installed_passage_model(model, precision)
        .ok_or_else(|| format!("{model} {precision} is not installed; run the ensure command"))?;
    Ok(PassageEncoder::load(&files, THREADS)?)
}

/// Cuts each document to at most `PASSAGE_TOKENS` content tokens, after title and text
/// are joined. Returns the passages and how many were cut. The cut keeps whole words:
/// the largest run of words that fits is kept, found by binary search.
fn cut_passages(enc: &PassageEncoder, corpus: &[Doc]) -> Res<(Vec<String>, usize)> {
    let mut cut = 0;
    let mut out = Vec::with_capacity(corpus.len());
    for doc in corpus {
        let joined = format!("{} {}", doc.title, doc.text);
        let words: Vec<&str> = joined.split_whitespace().collect();
        let whole = words.join(" ");
        if enc.count_tokens(&whole)? <= PASSAGE_TOKENS {
            out.push(whole);
            continue;
        }
        cut += 1;
        // lo always fits, hi never does.
        let (mut lo, mut hi) = (0usize, words.len());
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if enc.count_tokens(&words[..mid].join(" "))? <= PASSAGE_TOKENS {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        out.push(words[..lo].join(" "));
    }
    Ok((out, cut))
}

/// Batch effects: each of the first 64 passages is embedded alone, then in batches of 16
/// (mixed lengths). Reports the lowest and mean cosine between the two vectors.
fn cmd_consistency(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let set = load_set(&Path::new(args.get("data")?).join("scifact.json"))?;
    let mut encoder = load_encoder(model, precision)?;
    let (passages, _) = cut_passages(&encoder, &set.corpus[..64.min(set.corpus.len())])?;
    let refs: Vec<&str> = passages.iter().map(String::as_str).collect();
    let mut alone = Vec::new();
    for text in &refs {
        alone.push(encoder.embed(TextRole::Passage, &[*text])?.remove(0));
    }
    let mut batched = Vec::new();
    for chunk in refs.chunks(16) {
        batched.extend(encoder.embed(TextRole::Passage, chunk)?);
    }
    let cosines: Vec<f64> = alone
        .iter()
        .zip(&batched)
        .map(|(a, b)| f64::from(dot(a.as_slice(), b.as_slice())))
        .collect();
    let min = cosines.iter().copied().fold(f64::INFINITY, f64::min);
    let mean = cosines.iter().sum::<f64>() / cosines.len() as f64;
    println!(
        "{model} {precision}: alone vs batch of 16, min cosine {min:.6}, mean {mean:.6} over {}",
        cosines.len()
    );
    let out = Path::new(args.get("out")?).join(format!("consistency-{model}-{precision}.json"));
    write_json(
        &out,
        &json!({"model": model.to_string(), "precision": precision.to_string(), "min_cosine": min, "mean_cosine": mean, "n": cosines.len()}),
    )
}

fn write_json(path: &Path, value: &Value) -> Res<()> {
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    fs::write(path, serde_json::to_string_pretty(value)? + "\n")?;
    println!("wrote {}", path.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn cmd_ensure(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let store = ModelStore::default_location()?;
    let files = store.ensure_passage_model(model, precision, &mut |_| {})?;
    println!("{model} {precision}: {}", files.onnx.display());
    Ok(())
}

fn cmd_quality(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let set_name = args.get("set")?;
    let set = load_set(&Path::new(args.get("data")?).join(format!("{set_name}.json")))?;
    let mut encoder = load_encoder(model, precision)?;
    let (passages, cut) = cut_passages(&encoder, &set.corpus)?;
    let refs: Vec<&str> = passages.iter().map(String::as_str).collect();
    let docs = encoder.embed(TextRole::Passage, &refs)?;
    let queries: Vec<&str> = set.queries.iter().map(String::as_str).collect();
    let query_vectors = encoder.embed(TextRole::Query, &queries)?;

    let mut ndcg = Vec::with_capacity(queries.len());
    let mut recall = Vec::with_capacity(queries.len());
    for (qv, relevant) in query_vectors.iter().zip(&set.qrels) {
        let scores: Vec<f32> = docs
            .iter()
            .map(|d| dot(qv.as_slice(), d.as_slice()))
            .collect();
        let (n, r) = metrics(&ranking(&scores), relevant);
        ndcg.push(n);
        recall.push(r);
    }
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    println!(
        "{model} {precision} {set_name}: nDCG@10 {:.4}, Recall@10 {:.4} over {} queries, {cut} of {} passages cut",
        mean(&ndcg),
        mean(&recall),
        ndcg.len(),
        passages.len()
    );
    let out =
        Path::new(args.get("out")?).join(format!("quality-{model}-{precision}-{set_name}.json"));
    write_json(
        &out,
        &json!({
            "model": model.to_string(),
            "precision": precision.to_string(),
            "set": set_name,
            "dim": encoder.dim(),
            "passages": passages.len(),
            "passages_cut": cut,
            "queries": ndcg.len(),
            "ndcg10": mean(&ndcg),
            "recall10": mean(&recall),
            "per_query_ndcg10": ndcg,
            "per_query_recall10": recall,
        }),
    )
}

fn cmd_timing(args: &Args) -> Res<()> {
    let (model, precision) = (args.model()?, args.precision()?);
    let data = Path::new(args.get("data")?);
    let set = load_set(&data.join("scifact.json"))?;
    let load_avg = loadavg();

    let files = ModelStore::default_location()?
        .installed_passage_model(model, precision)
        .ok_or_else(|| format!("{model} {precision} is not installed; run the ensure command"))?;
    let start = Instant::now();
    let mut encoder = PassageEncoder::load(&files, THREADS)?;
    let load_ms = ms(start.elapsed());
    let rss_after_load = status_mib("VmRSS:");
    let peak_after_load = status_mib("VmHWM:");

    let (passages, _) = cut_passages(
        &encoder,
        &set.corpus[..TIMING_PASSAGES.min(set.corpus.len())],
    )?;
    let refs: Vec<&str> = passages.iter().map(String::as_str).collect();
    black_box(encoder.embed(TextRole::Passage, &refs[..16.min(refs.len())])?);

    let mut throughput = serde_json::Map::new();
    let mut best = (0usize, 0.0f64);
    for batch in BATCHES {
        let mut runs = Vec::new();
        for _ in 0..TIMING_RUNS {
            let start = Instant::now();
            for chunk in refs.chunks(batch) {
                black_box(encoder.embed(TextRole::Passage, chunk)?);
            }
            runs.push(refs.len() as f64 / start.elapsed().as_secs_f64());
        }
        let (median, _) = percentiles(runs);
        println!("{model} {precision} batch {batch}: {median:.1} passages per second");
        throughput.insert(batch.to_string(), json!(median));
        if median > best.1 {
            best = (batch, median);
        }
    }

    let mut query_ms = Vec::new();
    for query in set.queries.iter().take(QUERY_TIMINGS) {
        let start = Instant::now();
        black_box(encoder.embed(TextRole::Query, &[query.as_str()])?);
        query_ms.push(ms(start.elapsed()));
    }
    let (p50, p95) = percentiles(query_ms);
    let dim: usize = encoder.dim();
    let result = json!({
        "model": model.to_string(),
        "precision": precision.to_string(),
        "threads": THREADS,
        "dim": dim,
        "load_ms": load_ms,
        "rss_after_load_mib": rss_after_load,
        "peak_after_load_mib": peak_after_load,
        "peak_mib": status_mib("VmHWM:"),
        "rss_end_mib": status_mib("VmRSS:"),
        "passages_per_second": throughput,
        "best_batch": best.0,
        "best_passages_per_second": best.1,
        "query_p50_ms": p50,
        "query_p95_ms": p95,
        "loadavg_start": load_avg,
        "loadavg_end": loadavg(),
    });
    let out = Path::new(args.get("out")?).join(format!("timing-{model}-{precision}.json"));
    write_json(&out, &result)
}

// ---------------------------------------------------------------------------
// Summary: tables, bootstrap interval and the choice rule
// ---------------------------------------------------------------------------

/// One model at one precision, with its scores and timings.
struct Row {
    model: String,
    precision: String,
    sets: HashMap<String, Value>,
    timing: Option<Value>,
}

impl Row {
    fn english(&self) -> f64 {
        ENGLISH
            .iter()
            .map(|s| self.sets[*s]["ndcg10"].as_f64().unwrap_or(f64::NAN))
            .sum::<f64>()
            / ENGLISH.len() as f64
    }

    fn best_pps(&self) -> f64 {
        self.timing.as_ref().map_or(f64::NAN, |t| {
            t["best_passages_per_second"].as_f64().unwrap_or(f64::NAN)
        })
    }

    fn peak(&self) -> f64 {
        self.timing
            .as_ref()
            .map_or(f64::NAN, |t| t["peak_mib"].as_f64().unwrap_or(f64::NAN))
    }
}

/// 95% percentile bootstrap of the English mean over queries. Each set's queries are
/// resampled with replacement, the three set means are averaged, and the 2.5th and 97.5th
/// percentiles of those averages are returned.
fn english_interval(row: &Row) -> (f64, f64) {
    let per_set: Vec<Vec<f64>> = ENGLISH
        .iter()
        .map(|s| {
            row.sets[*s]["per_query_ndcg10"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default()
        })
        .collect();
    let mut rng = Rng(SEED);
    let mut means: Vec<f64> = (0..RESAMPLES)
        .map(|_| {
            per_set
                .iter()
                .map(|v| {
                    let n = v.len();
                    (0..n).map(|_| v[rng.below(n)]).sum::<f64>() / n as f64
                })
                .sum::<f64>()
                / per_set.len() as f64
        })
        .collect();
    means.sort_by(f64::total_cmp);
    let at = |p: f64| means[((RESAMPLES - 1) as f64 * p).round() as usize];
    (at(0.025), at(0.975))
}

fn load_rows(dir: &Path) -> Vec<Row> {
    let mut rows = Vec::new();
    for model in MODELS {
        for precision in PRECISIONS {
            let sets: HashMap<String, Value> = SETS
                .iter()
                .filter_map(|s| {
                    let v = read_json(&dir.join(format!("quality-{model}-{precision}-{s}.json")))
                        .ok()?;
                    Some((s.to_string(), v))
                })
                .collect();
            if !ENGLISH.iter().all(|s| sets.contains_key(*s)) {
                continue;
            }
            let timing = read_json(&dir.join(format!("timing-{model}-{precision}.json"))).ok();
            rows.push(Row {
                model: model.to_string(),
                precision: precision.to_string(),
                sets,
                timing,
            });
        }
    }
    rows
}

fn cmd_summary(args: &Args) -> Res<()> {
    let rows = load_rows(Path::new(args.get("out")?));
    if rows.is_empty() {
        return Err("no quality results found; run the quality command first".into());
    }
    println!("## Quality (nDCG@10 unless stated)\n");
    println!(
        "| Model | Precision | SciFact | NFCorpus | XQuAD-en | English mean (95% interval) | XQuAD-de | XQuAD-es | XQuAD-hi | XQuAD-zh | Recall@10 English |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|");
    for row in &rows {
        let n = |s: &str| {
            row.sets
                .get(s)
                .and_then(|v| v["ndcg10"].as_f64())
                .map_or("-".into(), |x| format!("{x:.4}"))
        };
        let (lo, hi) = english_interval(row);
        let recall: f64 = ENGLISH
            .iter()
            .map(|s| row.sets[*s]["recall10"].as_f64().unwrap_or(0.0))
            .sum::<f64>()
            / ENGLISH.len() as f64;
        println!(
            "| {} | {} | {} | {} | {} | **{:.4}** ({lo:.4} to {hi:.4}) | {} | {} | {} | {} | {recall:.4} |",
            row.model,
            row.precision,
            n("scifact"),
            n("nfcorpus"),
            n("xquad-en"),
            row.english(),
            n("xquad-de"),
            n("xquad-es"),
            n("xquad-hi"),
            n("xquad-zh"),
        );
    }
    println!("\n## Speed and memory (4 threads)\n");
    println!(
        "| Model | Precision | Load ms | RSS after load MiB | Peak MiB | Passages/s b1 | b4 | b8 | b16 | Best | Query p50 ms | Query p95 ms | Load average at start |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for row in &rows {
        let Some(t) = &row.timing else {
            println!(
                "| {} | {} | not measured | | | | | | | | | | |",
                row.model, row.precision
            );
            continue;
        };
        let pps = |b: &str| {
            t["passages_per_second"][b]
                .as_f64()
                .map_or("-".into(), |x| format!("{x:.1}"))
        };
        let f = |k: &str| t[k].as_f64().map_or("-".into(), |x| format!("{x:.1}"));
        println!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.1} (batch {}) | {} | {} | {} |",
            row.model,
            row.precision,
            f("load_ms"),
            f("rss_after_load_mib"),
            f("peak_mib"),
            pps("1"),
            pps("4"),
            pps("8"),
            pps("16"),
            row.best_pps(),
            t["best_batch"],
            f("query_p50_ms"),
            f("query_p95_ms"),
            t["loadavg_start"].as_str().unwrap_or("?"),
        );
    }
    println!("\n## Choice\n");
    print_choice(&rows);
    Ok(())
}

/// Applies the fixed rule. Int8 is used unless it loses more than 2 points of English
/// score against full precision of the same model. Models within 2 points of the best
/// are equal. Of those, multilingual-e5-small wins if it does at least 20 passages per
/// second and peaks under 400 MiB; otherwise the fastest equal model wins.
fn print_choice(rows: &[Row]) {
    let mut candidates: Vec<&Row> = Vec::new();
    for model in MODELS {
        let pick = |p: &str| rows.iter().find(|r| r.model == model && r.precision == p);
        let (full, int8) = (pick("full"), pick("int8"));
        let chosen = match (full, int8) {
            (Some(f), Some(i)) if f.english() - i.english() > FULL_VS_INT8_LIMIT => Some(f),
            (_, Some(i)) => Some(i),
            (Some(f), None) => Some(f),
            _ => None,
        };
        candidates.extend(chosen);
    }
    let Some(best) = candidates.iter().map(|r| r.english()).reduce(f64::max) else {
        println!("No candidates.");
        return;
    };
    let equals: Vec<&Row> = candidates
        .iter()
        .copied()
        .filter(|r| r.english() >= best - TIE_MARGIN)
        .collect();
    let names = |v: &[&Row]| {
        v.iter()
            .map(|r| format!("{} {}", r.model, r.precision))
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!(
        "Candidates (precision chosen by the rule): {}",
        names(&candidates)
    );
    println!(
        "Best English score {best:.4}; equal within 2 points: {}",
        names(&equals)
    );
    let e5 = equals.iter().find(|r| r.model == "e5-small").copied();
    let winner = match e5 {
        Some(r) if r.best_pps() >= E5_MIN_PASSAGES_PER_SECOND && r.peak() < E5_MAX_PEAK_MIB => {
            println!(
                "multilingual-e5-small passes the speed and memory test ({:.1} passages/s, peak {:.0} MiB).",
                r.best_pps(),
                r.peak()
            );
            Some(r)
        }
        _ => {
            if let Some(r) = e5 {
                println!(
                    "multilingual-e5-small fails the test ({:.1} passages/s, peak {:.0} MiB).",
                    r.best_pps(),
                    r.peak()
                );
            }
            equals
                .iter()
                .copied()
                .max_by(|a, b| a.best_pps().total_cmp(&b.best_pps()))
        }
    };
    match winner {
        Some(r) => println!(
            "**Choice: {} {}** ({:.4} English).",
            r.model,
            r.precision,
            r.english()
        ),
        None => println!("No choice."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndcg_and_recall_on_a_hand_worked_ranking() {
        // Relevant docs 0 and 2, ranked first and third: DCG = 1 + 1/log2(4) = 1.5,
        // ideal = 1 + 1/log2(3) = 1.63093, so nDCG = 0.91972.
        let (ndcg, recall) = metrics(&[0, 1, 2], &[(0, 1.0), (2, 1.0)]);
        assert!((ndcg - 0.919_721).abs() < 1e-5, "{ndcg}");
        assert!((recall - 1.0).abs() < 1e-12);
    }

    #[test]
    fn graded_gains_and_misses() {
        // Doc 1 (grade 1) is ranked above doc 0 (grade 2):
        // DCG = 1 + 2/log2(3) = 2.26186, ideal = 2 + 1/log2(3) = 2.63093.
        let (ndcg, recall) = metrics(&[1, 0], &[(0, 2.0), (1, 1.0)]);
        assert!((ndcg - 0.859_72).abs() < 1e-4, "{ndcg}");
        assert!((recall - 1.0).abs() < 1e-12);
        // The only relevant document is at rank 11, outside the top 10.
        let mut ranked: Vec<usize> = (1..=10).collect();
        ranked.push(0);
        let (ndcg, recall) = metrics(&ranked, &[(0, 1.0)]);
        assert_eq!((ndcg, recall), (0.0, 0.0));
    }

    #[test]
    fn ranking_sorts_by_score_then_index() {
        assert_eq!(ranking(&[0.1, 0.9, 0.9, -1.0]), vec![1, 2, 0, 3]);
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let (median, p95) = percentiles(vec![4.0, 1.0, 3.0, 2.0]);
        assert!((median - 2.5).abs() < 1e-12);
        assert_eq!(p95, 4.0);
        assert_eq!(percentiles(vec![5.0]), (5.0, 5.0));
    }

    #[test]
    fn dot_product_of_unit_vectors_is_cosine() {
        let a = [0.6f32, 0.8];
        assert!((dot(&a, &a) - 1.0).abs() < 1e-6);
        assert!(dot(&a, &[-0.8, 0.6]).abs() < 1e-6);
    }
}
