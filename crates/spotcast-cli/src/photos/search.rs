//! `spotcast photos search`: embeds the description, scores every stored photo and
//! prints the best ones.

use std::cmp::Ordering;
use std::io::{self, Write};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::json;
use spotcast_models::{Precision, TextEncoder};

use super::store::Store;
use super::{
    ModelArgs, default_text_precision, download_progress, escape_control, index_path, model_store,
    resolve_threads, warn_about_photo_precision,
};

#[derive(Args)]
pub struct SearchArgs {
    /// What to look for, for example "blue t-shirt near a slide".
    pub text: String,
    /// How many photos to print.
    #[arg(long, default_value_t = 10)]
    pub limit: usize,
    /// Print a JSON array of {"rank", "score", "path"} instead of text.
    #[arg(long)]
    pub json: bool,
    /// Weights for the text model: full or int8. Default: int8 for siglip2, full for clip.
    #[arg(long, value_parser = parse_text_precision)]
    pub text_precision: Option<Precision>,
    #[command(flatten)]
    pub common: ModelArgs,
}

/// One photo that matched.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub score: f32,
    pub path: String,
}

fn parse_text_precision(s: &str) -> std::result::Result<Precision, String> {
    s.parse().map_err(|e: spotcast_models::Error| e.to_string())
}

/// Keeps the best `limit` hits. Higher scores come first; equal scores are ordered by
/// path, so the result does not depend on the order the rows were read in.
pub struct TopHits {
    limit: usize,
    hits: Vec<Hit>,
}

/// Whether a hit with `score` and `path` ranks above `other`.
fn precedes(score: f32, path: &str, other: &Hit) -> bool {
    match score.total_cmp(&other.score) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => path < other.path.as_str(),
    }
}

impl TopHits {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            hits: Vec::with_capacity(limit.min(1024)),
        }
    }

    pub fn offer(&mut self, score: f32, path: &str) {
        if self.limit == 0 {
            return;
        }
        if self.hits.len() == self.limit {
            match self.hits.last() {
                Some(last) if precedes(score, path, last) => {}
                _ => return,
            }
        }
        let at = self.hits.partition_point(|h| !precedes(score, path, h));
        self.hits.insert(
            at,
            Hit {
                score,
                path: path.to_string(),
            },
        );
        self.hits.truncate(self.limit);
    }

    pub fn into_hits(self) -> Vec<Hit> {
        self.hits
    }
}

/// Dot product of a unit query with a stored vector given as little-endian f32 bytes.
/// Both are unit length, so this is the cosine similarity.
fn score(query: &[f32], vector: &[u8]) -> f32 {
    let (words, _) = vector.as_chunks::<4>();
    query
        .iter()
        .zip(words)
        .map(|(q, word)| q * f32::from_le_bytes(*word))
        .sum()
}

pub fn run(args: SearchArgs) -> Result<()> {
    let text = args.text.trim();
    if text.is_empty() {
        bail!(
            "the search text is empty; try: spotcast photos search \"blue t-shirt near a slide\""
        );
    }
    if args.limit == 0 {
        bail!("--limit must be at least 1");
    }
    let common = &args.common;
    let threads = resolve_threads(common.threads)?;
    let (model, photo_precision) = (common.model, common.photo_precision);
    let text_precision = args
        .text_precision
        .unwrap_or_else(|| default_text_precision(model));
    warn_about_photo_precision(model, photo_precision);
    let path = index_path(common)?;

    let Some(store) = Store::open_read_only(&path)? else {
        bail!(
            "there is no photo index at {}. Index a folder first: spotcast photos index <DIR>",
            path.display()
        );
    };
    store.check_model(&model.to_string(), &photo_precision.to_string())?;
    let count = store.photo_count()?;
    if count == 0 {
        bail!(
            "the photo index at {} is empty. Index a folder first: spotcast photos index <DIR>",
            path.display()
        );
    }
    let settings = store.settings()?.context(
        "the photo index has photos but no settings; rebuild it with spotcast photos index",
    )?;

    let started = Instant::now();
    let models = model_store()?;
    eprintln!(
        "Checking the {model} ({text_precision}) text model in {}. Any file that is missing is downloaded first and checked against its SHA-256 hash.",
        models.root().display()
    );
    let files = models.ensure_text(model, text_precision, &mut download_progress())?;
    let mut encoder = TextEncoder::load(&files, threads)?;
    eprintln!("model load: {} ms", started.elapsed().as_millis());
    if encoder.dim() != settings.dim {
        bail!(
            "the index has {}-number vectors but the text model makes {}-number vectors",
            settings.dim,
            encoder.dim()
        );
    }

    let started = Instant::now();
    let query = encoder.embed(text)?;
    eprintln!("text embedding: {} ms", started.elapsed().as_millis());

    let started = Instant::now();
    let dim = settings.dim;
    let mut top = TopHits::new(args.limit);
    store.for_each_vector(|photo, vector| {
        if vector.len() != dim * 4 {
            bail!("the index entry for {photo} has the wrong length");
        }
        top.offer(score(query.as_slice(), vector), photo);
        Ok(())
    })?;
    let hits = top.into_hits();
    eprintln!(
        "comparison: {} ms over {count} photos",
        started.elapsed().as_millis()
    );

    print_hits(&hits, args.json)
}

fn print_hits(hits: &[Hit], json: bool) -> Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if json {
        let items: Vec<_> = hits
            .iter()
            .enumerate()
            .map(|(i, h)| {
                json!({
                    "rank": i + 1,
                    "score": (f64::from(h.score) * 1000.0).round() / 1000.0,
                    "path": h.path,
                })
            })
            .collect();
        writeln!(out, "{}", serde_json::Value::Array(items))?;
    } else {
        for (i, hit) in hits.iter().enumerate() {
            writeln!(
                out,
                "{:>3}. {:.3}  {}",
                i + 1,
                hit.score,
                escape_control(&hit.path)
            )?;
        }
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_best_hits_in_order() {
        let mut top = TopHits::new(3);
        for (score, path) in [(0.1, "d"), (0.9, "a"), (0.5, "c"), (0.7, "b"), (0.2, "e")] {
            top.offer(score, path);
        }
        let paths: Vec<_> = top.into_hits().into_iter().map(|h| h.path).collect();
        assert_eq!(paths, ["a", "b", "c"]);
    }

    #[test]
    fn ties_are_broken_by_path() {
        let mut top = TopHits::new(2);
        for path in ["photo-c", "photo-a", "photo-b"] {
            top.offer(0.5, path);
        }
        let paths: Vec<_> = top.into_hits().into_iter().map(|h| h.path).collect();
        assert_eq!(paths, ["photo-a", "photo-b"]);
    }

    #[test]
    fn order_of_arrival_does_not_matter() {
        let items = [(0.3, "x"), (0.3, "w"), (0.8, "z"), (0.3, "y")];
        let mut forward = TopHits::new(4);
        let mut backward = TopHits::new(4);
        for (s, p) in items {
            forward.offer(s, p);
        }
        for (s, p) in items.iter().rev() {
            backward.offer(*s, p);
        }
        assert_eq!(forward.into_hits(), backward.into_hits());
    }

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(escape_control("a\x1b[31mb\n"), "a\\u{1b}[31mb\\u{a}");
        assert_eq!(escape_control("plain é"), "plain é");
    }

    #[test]
    fn score_is_a_dot_product_of_little_endian_bytes() {
        let vector: Vec<u8> = [0.6f32, 0.8].iter().flat_map(|x| x.to_le_bytes()).collect();
        let s = score(&[1.0, 0.0], &vector);
        assert!((s - 0.6).abs() < 1e-6);
    }
}
