//! Measures combined search on the fixed test queries, through `search::run` with the real
//! text model. Ignored by default. Run it with `eval/run_search_eval.sh`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rusqlite::Connection;
use spotcast_core::queue::{JobHandler, Queue, Step};
use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::text::TextHandler;
use spotcast_core::{ChangeSink, Database, SystemClock, folders};
use spotcast_proto::{MAX_SEARCH_LIMIT, ResultItem};

use super::tests::NoBattery;
use super::*;
use crate::passage_embed::PassageModelSource;
use crate::passage_embed::{EmbedHandler, UNLOAD_AFTER};
use crate::passage_index::PassageIndex;
use crate::passage_model::{MiniLmQuerySource, MiniLmSource};
use crate::query_model::QueryModel;

const PASSES: usize = 3;
const UNLOAD_AFTER_QUERY: std::time::Duration = crate::engine::QUERY_MODEL_UNLOAD_AFTER;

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

/// The order before meaning search: good name matches, then keyword matches, then weak
/// ones. `keywords` is the list of file names that stands between them.
fn old_order(names: &NameIndex, query: &str, limit: usize, keywords: Vec<String>) -> Vec<String> {
    let hits = names.search(&query.replace('"', ""), limit, None, &|| false);
    let (good, weak): (Vec<_>, Vec<_>) = hits
        .into_iter()
        .partition(|h| h.tier <= spotcast_core::names::NameTier::Contains);
    let mut out: Vec<String> = Vec::new();
    for name in good
        .into_iter()
        .map(|h| h.name)
        .chain(keywords)
        .chain(weak.into_iter().map(|h| h.name))
    {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out.truncate(limit);
    out
}

/// For the evaluation only: keyword search that needs any one of the words, not all of
/// them. It is a fairer match for long questions than today's search.
fn any_word(conn: &Connection, query: &str, limit: usize) -> Vec<String> {
    let words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\""))
        .collect();
    let mut stmt = conn
        .prepare(
            "SELECT f.name FROM sections_fts JOIN sections s ON s.id = sections_fts.rowid \
             JOIN files f ON f.id = s.file_id WHERE sections_fts MATCH ?1 \
             ORDER BY rank, sections_fts.rowid",
        )
        .unwrap();
    let mut out: Vec<String> = Vec::new();
    let mut rows = stmt.query([words.join(" OR ")]).unwrap();
    while out.len() < limit {
        let Some(row) = rows.next().unwrap() else {
            break;
        };
        let name: String = row.get(0).unwrap();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// One whole search, as the engine runs it: the file names, the time to the last partial
/// list and the time to the end, both in milliseconds.
fn timed(
    corpus: &Corpus,
    conn: &Connection,
    meaning: &MeaningSearch<'_>,
    query: &str,
) -> (Vec<String>, f64, f64) {
    let started = Instant::now();
    let mut partial_at = 0.0;
    let outcome = run(
        &corpus.names,
        conn,
        query,
        MAX_SEARCH_LIMIT as usize,
        None,
        Some(meaning),
        None,
        &Ranking::none(),
        &|| false,
        &mut |_, _| partial_at = started.elapsed().as_secs_f64() * 1000.0,
    )
    .unwrap();
    let total = started.elapsed().as_secs_f64() * 1000.0;
    let Outcome::Done(found) = outcome else {
        panic!("cancelled")
    };
    (names_of(&found.items), partial_at, total)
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
    let failed = AtomicBool::new(false);

    // The first search of a fresh engine: no model loaded, no vectors in memory.
    for _ in 0..PASSES {
        let index = PassageIndex::new(MiniLmSource::new(None).key());
        let model = QueryModel::new(Arc::new(MiniLmQuerySource::new(None)), UNLOAD_AFTER_QUERY);
        let meaning = MeaningSearch {
            index: &index,
            model: &model,
            failed: &failed,
        };
        let (_, partial, total) = timed(&corpus, &conn, &meaning, &queries[0].query);
        println!(
            "first search, model not loaded: names and contents {partial:.0} ms, all {total:.0} ms"
        );
    }

    let mut times = Vec::new();
    let mut fused = Vec::new();
    let mut alone = Vec::new();
    for pass in 0..PASSES {
        // A new model each pass, so that no query vector comes from the cache.
        let (index, model) = meaning_parts(&corpus);
        model.warm_up();
        while !model.is_loaded() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let meaning = MeaningSearch {
            index: &index,
            model: &model,
            failed: &failed,
        };
        for q in &queries {
            let (found, _, total) = timed(&corpus, &conn, &meaning, &q.query);
            times.push(total);
            if pass == 0 {
                fused.push(found);
                let searched = !q.query.contains('"') && is_description(&q.query);
                alone.push(if searched {
                    by_meaning(&corpus, &index, &model, &q.query)
                        .into_iter()
                        .filter(|h| h.1 >= MIN_MEANING_SCORE)
                        .map(|h| h.0)
                        .collect()
                } else {
                    Vec::new()
                });
            }
        }
    }

    let today: Vec<Vec<String>> = queries
        .iter()
        .map(|q| {
            let hits = keywords::search(&conn, &q.query, limit, None).unwrap();
            let names = hits.into_iter().map(|h| h.file.name).collect();
            old_order(&corpus.names, &q.query, limit, names)
        })
        .collect();
    let strict: Vec<Vec<String>> = queries
        .iter()
        .map(|q| {
            old_order(
                &corpus.names,
                &q.query,
                limit,
                any_word(&conn, &q.query, limit),
            )
        })
        .collect();
    report("today: names and keywords (every word)", &queries, &today);
    report(
        "stricter baseline: names and keywords (any word)",
        &queries,
        &strict,
    );
    report("meaning alone", &queries, &alone);
    report("fused (search::run)", &queries, &fused);

    println!("\nfused, queries without the right file first:");
    for (number, (q, found)) in queries.iter().zip(&fused).enumerate() {
        let rank = score(found, &q.files).2;
        let meant = is_description(&q.query);
        if rank != Some(1) {
            println!(
                "  {:>2} {:<11} rank {rank:?}, searched by meaning: {meant}",
                number + 1,
                q.class
            );
        }
    }
    let skipped = queries.iter().filter(|q| !is_description(&q.query)).count();
    println!("test queries never searched by meaning: {skipped}");
    println!(
        "\ntime per search, model loaded: p50 {:.1} ms, p95 {:.1} ms",
        percentile(&mut times, 0.5),
        percentile(&mut times, 0.95)
    );
}

#[derive(serde::Deserialize)]
struct Development {
    set: String,
    query: String,
    files: Vec<String>,
}

/// The files and scores of meaning search alone, with no minimum score.
fn by_meaning(
    corpus: &Corpus,
    index: &PassageIndex,
    model: &QueryModel,
    text: &str,
) -> Vec<(String, f32)> {
    let conn = corpus.db.reader().unwrap();
    let vector = model.embed(text, &|| false).unwrap().unwrap();
    index
        .search(&conn, &vector, MAX_MEANING, -1.0, None, &|| false)
        .unwrap()
        .into_iter()
        .map(|h| (h.file.name, h.score))
        .collect()
}

fn meaning_parts(corpus: &Corpus) -> (PassageIndex, QueryModel) {
    let index = PassageIndex::new(MiniLmSource::new(None).key());
    index.refresh(&corpus.db.reader().unwrap()).unwrap();
    let model = QueryModel::new(Arc::new(MiniLmQuerySource::new(None)), UNLOAD_AFTER_QUERY);
    (index, model)
}

/// The rule of decision 16, fixed before measuring: the highest cut-off, in steps of 0.05,
/// that keeps at least 95% of the correct hits that were in the top 10 without one.
#[test]
#[ignore = "chooses the minimum score; needs the text model and SPOTCAST_SEARCH_EVAL"]
fn minimum_score_on_the_development_queries() {
    let dir = eval_dir();
    let development: Vec<Development> =
        serde_json::from_slice(&std::fs::read(dir.join("development.json")).unwrap()).unwrap();
    let unrelated = std::fs::read_to_string(dir.join("../../unrelated_queries.txt")).unwrap();
    let corpus = corpus(&dir);
    let (index, model) = meaning_parts(&corpus);

    let mut correct: Vec<(String, f32)> = Vec::new();
    let mut skipped = 0;
    for q in &development {
        if !is_description(&q.query) {
            skipped += 1;
            continue;
        }
        let hits = by_meaning(&corpus, &index, &model, &q.query);
        correct.extend(
            hits.iter()
                .take(10)
                .filter(|(name, _)| q.files.contains(name))
                .map(|(_, score)| (q.set.clone(), *score)),
        );
    }
    let unrelated: Vec<Vec<f32>> = unrelated
        .lines()
        .map(|line| {
            assert!(is_description(line), "{line}");
            let hits = by_meaning(&corpus, &index, &model, line);
            hits.iter().map(|h| h.1).collect()
        })
        .collect();

    println!(
        "development queries: {}, of which {skipped} are never searched by meaning",
        development.len()
    );
    println!("correct hits in the top 10: {}", correct.len());
    println!("unrelated queries: {}", unrelated.len());
    println!("\ncut-off  kept     xquad  scifact  unrelated with a file  files per unrelated");
    let kept = |set: Option<&str>, cut: f32| {
        let of: Vec<_> = correct
            .iter()
            .filter(|c| set.is_none_or(|s| c.0 == s))
            .collect();
        of.iter().filter(|c| c.1 >= cut).count() as f64 / of.len() as f64
    };
    for step in 0..=12_u8 {
        let cut = f32::from(step) * 0.05;
        let shown: Vec<usize> = unrelated
            .iter()
            .map(|scores| scores.iter().filter(|&&s| s >= cut).count())
            .collect();
        println!(
            "{cut:>7.2}  {:.5}  {:>6.3}  {:>7.3}  {:>21}  {:>19.2}",
            kept(None, cut),
            kept(Some("xquad"), cut),
            kept(Some("scifact"), cut),
            shown.iter().filter(|&&n| n > 0).count(),
            shown.iter().sum::<usize>() as f64 / shown.len() as f64
        );
    }
}

/// True if the text has the word, or a longer word that starts with it, which is what
/// keyword search counts as a match of the last word typed.
fn contains(text: &str, word: &str) -> bool {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(word))
}

/// How much of the top of the list has the word, for one-word searches.
#[test]
#[ignore = "measures one-word searches; needs the text model and SPOTCAST_SEARCH_EVAL"]
fn one_word_searches() {
    let dir = eval_dir();
    let words: Vec<String> =
        serde_json::from_slice(&std::fs::read(dir.join("words.json")).unwrap()).unwrap();
    let corpus = corpus(&dir);
    let conn = corpus.db.reader().unwrap();
    let limit = MAX_SEARCH_LIMIT as usize;
    let failed = AtomicBool::new(false);
    let (index, model) = meaning_parts(&corpus);
    model.warm_up();
    while !model.is_loaded() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let meaning = MeaningSearch {
        index: &index,
        model: &model,
        failed: &failed,
    };

    let has = |name: &str, word: &str| {
        let text = std::fs::read_to_string(dir.join("corpus").join(name)).unwrap();
        contains(&text, word)
    };
    let mut before = (0.0, 0);
    let mut now = (0.0, 0);
    let (mut by_meaning_only, mut lost) = (0, 0);
    for word in &words {
        let hits = keywords::search(&conn, word, limit, None).unwrap();
        let names = hits.into_iter().map(|h| h.file.name).collect();
        let old = old_order(&corpus.names, word, limit, names);
        let (new, _, _) = timed(&corpus, &conn, &meaning, word);
        let mut with_word = [0, 0];
        for (i, (list, total)) in [(&old, &mut before), (&new, &mut now)]
            .into_iter()
            .enumerate()
        {
            let top = &list[..list.len().min(10)];
            with_word[i] = top.iter().filter(|n| has(n, word)).count();
            total.0 += with_word[i] as f64 / top.len().max(1) as f64;
            total.1 += with_word[i];
        }
        lost += with_word[0].saturating_sub(with_word[1]);
        by_meaning_only += new.iter().take(10).filter(|n| !old.contains(n)).count();
    }
    let n = words.len() as f64;
    println!("\none-word searches: {}", words.len());
    for (title, total) in [("before meaning search", before), ("search::run", now)] {
        println!(
            "  {title:<22} share of the first 10 with the word {:.3}, files with it {:.2}",
            total.0 / n,
            total.1 as f64 / n
        );
    }
    println!(
        "  files with the word pushed out of the first 10: {lost}; files in the first 10 \
         that only meaning found: {by_meaning_only}"
    );
}
