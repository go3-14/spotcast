//! Measures combined search on the fixed test queries, through `search::run` with the real
//! text model. Ignored by default. Run it with `eval/run_search_eval.sh`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use spotcast_core::queue::{JobHandler, Queue, Step};
use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::text::TextHandler;
use spotcast_core::{ChangeSink, Database, SystemClock, folders};
use spotcast_proto::{MAX_SEARCH_LIMIT, ResultItem};

use super::tests::NoBattery;
use super::*;
use crate::passage_embed::{EmbedHandler, UNLOAD_AFTER};
use crate::passage_model::MiniLmSource;

const PASSES: usize = 3;

#[derive(serde::Deserialize)]
struct Query {
    class: String,
    query: String,
    files: Vec<String>,
}

const CLASSES: [&str; 5] = ["xquad", "scifact", "exact_name", "typo_name", "rare_words"];

fn eval_dir() -> PathBuf {
    std::env::var_os("SPOTCAST_SEARCH_EVAL")
        .map(PathBuf::from)
        .expect("SPOTCAST_SEARCH_EVAL is the folder that make_search_set.py wrote")
}

struct Corpus {
    db: Arc<Database>,
    names: NameIndex,
}

/// Indexes the corpus, text and passage vectors, or opens the index of an earlier run.
fn corpus(dir: &Path) -> Corpus {
    let path = dir.join("index.db");
    let new = !path.exists();
    let db = Arc::new(Database::open(&path).unwrap());
    if new {
        let started = Instant::now();
        let folder = db
            .write(|tx| folders::add(tx, &dir.join("corpus")))
            .unwrap();
        Scanner::new(db.clone(), Arc::new(()) as Arc<dyn ChangeSink>)
            .scan_folder(&folder, &ScanOptions::default(), &AtomicBool::new(false))
            .unwrap();
        let handlers: Vec<Arc<dyn JobHandler>> = vec![
            Arc::new(TextHandler::new(db.clone())),
            Arc::new(EmbedHandler::new(
                db.clone(),
                Arc::new(MiniLmSource::new(None)),
                UNLOAD_AFTER,
            )),
        ];
        let queue = Queue::new(
            db.clone(),
            handlers,
            Arc::new(NoBattery),
            Arc::new(SystemClock),
        )
        .unwrap();
        while matches!(queue.run_once().unwrap(), Step::Ran { .. }) {}
        println!("indexed in {:.0} s", started.elapsed().as_secs_f64());
    }
    let names = NameIndex::load(&db.reader().unwrap()).unwrap();
    Corpus { db, names }
}

/// The share of the right files in the first 10, and 1 / the rank of the first one.
fn score(found: &[String], relevant: &[String]) -> (f64, f64, Option<usize>) {
    let top = &found[..found.len().min(10)];
    let hits = relevant.iter().filter(|f| top.contains(f)).count();
    let first = top.iter().position(|f| relevant.contains(f)).map(|p| p + 1);
    (
        hits as f64 / relevant.len() as f64,
        first.map_or(0.0, |r| 1.0 / r as f64),
        first,
    )
}

/// Recall@10 and mean reciprocal rank, per class and in total.
fn report(title: &str, queries: &[Query], results: &[Vec<String>]) {
    println!("\n{title}\n  class        queries  recall@10  MRR@10");
    let mut total = (0.0, 0.0);
    for class in CLASSES {
        let (mut n, mut recall, mut mrr) = (0, 0.0, 0.0);
        for (q, found) in queries.iter().zip(results) {
            if q.class == class {
                let (r, m, _) = score(found, &q.files);
                (n, recall, mrr) = (n + 1, recall + r, mrr + m);
            }
        }
        total = (total.0 + recall, total.1 + mrr);
        println!(
            "  {class:<12} {n:>7}  {:>9.3}  {:>6.3}",
            recall / f64::from(n),
            mrr / f64::from(n)
        );
    }
    let n = queries.len() as f64;
    println!(
        "  {:<12} {:>7}  {:>9.3}  {:>6.3}",
        "total",
        queries.len(),
        total.0 / n,
        total.1 / n
    );
}

fn names_of(items: &[ResultItem]) -> Vec<String> {
    items.iter().map(|i| i.name.clone()).collect()
}

fn percentile(times: &mut [f64], p: f64) -> f64 {
    times.sort_by(f64::total_cmp);
    times[((times.len() as f64 * p).ceil() as usize).saturating_sub(1)]
}

#[test]
#[ignore = "measures search; needs the text model and SPOTCAST_SEARCH_EVAL"]
fn combined_search_on_the_test_queries() {
    let dir = eval_dir();
    let queries: Vec<Query> =
        serde_json::from_slice(&std::fs::read(dir.join("test.json")).unwrap()).unwrap();
    let corpus = corpus(&dir);
    let conn = corpus.db.reader().unwrap();
    let limit = MAX_SEARCH_LIMIT as usize;
    let mut times = Vec::new();
    let mut results = Vec::new();
    for pass in 0..PASSES {
        for q in &queries {
            let started = Instant::now();
            let outcome = run(
                &corpus.names,
                &conn,
                &q.query,
                limit,
                None,
                None,
                None,
                &Ranking::none(),
                &|| false,
                &mut |_, _| {},
            )
            .unwrap();
            times.push(started.elapsed().as_secs_f64() * 1000.0);
            let Outcome::Done(found) = outcome else {
                panic!("cancelled")
            };
            if pass == 0 {
                results.push(names_of(&found.items));
            }
        }
    }
    report("search::run", &queries, &results);
    println!(
        "\ntime per search: p50 {:.1} ms, p95 {:.1} ms",
        percentile(&mut times, 0.5),
        percentile(&mut times, 0.95)
    );
}
