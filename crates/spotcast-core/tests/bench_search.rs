//! Timing of keyword search on generated corpora. Ignored by default. Run with:
//! `cargo test --release -p spotcast-core --test bench_search -- --ignored --nocapture`
//!
//! Two corpora are used. "syllable" is a hard case: 5,000 words built from 16 syllables,
//! so each two-letter start covers a large share of the vocabulary. "natural" has 30,000
//! pronounceable words with varied first letters and lengths. Both use 1/rank frequencies
//! and commas, so that a phrase of common words often fails the literal check.
//! Data lives in the target folder, not in `/tmp`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use spotcast_core::keywords::search;
use spotcast_core::queue::{Clock, PowerSource, Step, SystemClock};
use spotcast_core::text::TextHandler;
use spotcast_core::{Database, JobHandler, JobKind, Queue};

const FILES: usize = 20_000;
const FILE_BYTES: usize = 4_096;
const LIMIT: usize = 20;
const QUERIES_PER_KIND: usize = 20;
const TARGET_MS: f64 = 50.0;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

struct NoBattery;

impl PowerSource for NoBattery {
    fn on_battery(&self) -> bool {
        false
    }
}

/// 5,000 words, each made of 16 syllables. Word `i` has 3 syllables, or 4 from 4,096 on.
fn syllable_words() -> Vec<String> {
    const SYLLABLES: [&str; 16] = [
        "ka", "lo", "mi", "re", "tu", "sa", "no", "vi", "de", "pa", "ro", "shi", "ta", "be", "gu",
        "fe",
    ];
    (0..5_000)
        .map(|i| {
            let count = if i < 4096 { 3 } else { 4 };
            (0..count)
                .rev()
                .map(|d| SYLLABLES[(i >> (4 * d)) & 15])
                .collect()
        })
        .collect()
}

/// 30,000 distinct pronounceable words of 3 to 10 letters, many starting with a vowel.
fn natural_words() -> Vec<String> {
    const CONSONANTS: &[u8] = b"bcdfghjklmnprstvwz";
    const VOWELS: &[u8] = b"aeiou";
    let mut rng = Rng(0x5EED_0001);
    let mut seen = HashSet::new();
    let mut words = Vec::new();
    while words.len() < 30_000 {
        let len = 3 + rng.below(8);
        let starts_with_vowel = rng.below(4) == 0;
        let word: String = (0..len)
            .map(|i| {
                let vowel = (i % 2 == 1) != starts_with_vowel;
                let set = if vowel { VOWELS } else { CONSONANTS };
                char::from(set[rng.below(set.len())])
            })
            .collect();
        if seen.insert(word.clone()) {
            words.push(word);
        }
    }
    words
}

/// Cumulative weights for ranks following 1/rank, so common words dominate.
fn zipf_cdf(n: usize) -> Vec<f64> {
    let weights: Vec<f64> = (1..=n).map(|r| 1.0 / r as f64).collect();
    let total: f64 = weights.iter().sum();
    let mut acc = 0.0;
    weights
        .iter()
        .map(|w| {
            acc += w / total;
            acc
        })
        .collect()
}

fn sample(cdf: &[f64], rng: &mut Rng) -> usize {
    let u = rng.unit();
    cdf.partition_point(|&c| c < u).min(cdf.len() - 1)
}

/// Text of about `FILE_BYTES` bytes. Words are separated by a comma and a space about
/// three times in five, and by a space otherwise, with a line break every few words.
fn make_text(rng: &mut Rng, words: &[String], cdf: &[f64]) -> String {
    let mut text = String::with_capacity(FILE_BYTES + 32);
    let mut in_line = 0;
    while text.len() < FILE_BYTES {
        text.push_str(&words[sample(cdf, rng)]);
        in_line += 1;
        if in_line >= 8 + rng.below(8) {
            text.push('\n');
            in_line = 0;
        } else if rng.below(5) < 3 {
            text.push_str(", ");
        } else {
            text.push(' ');
        }
    }
    text
}

/// Writes the corpus and indexes it through the real queue. Returns the corpus size, some
/// bigrams that occur in it, and the time spent indexing.
fn build(
    dir: &Path,
    db: Arc<Database>,
    words: &[String],
    cdf: &[f64],
) -> (u64, Vec<String>, Duration) {
    let content = dir.join("content");
    fs::create_dir_all(&content).unwrap();
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut bytes = 0u64;
    let mut bigrams = Vec::new();
    let mut entries = Vec::with_capacity(FILES);
    for i in 0..FILES {
        let text = make_text(&mut rng, words, cdf);
        bytes += text.len() as u64;
        if i % 1000 == 0 {
            let mut pair = text.split_whitespace();
            if let (Some(a), Some(b)) = (pair.next(), pair.next()) {
                bigrams.push(format!("{a} {b}"));
            }
        }
        let path = content.join(format!("f{i:05}.txt"));
        fs::write(&path, &text).unwrap();
        entries.push((path.display().to_string(), format!("f{i:05}.txt")));
    }
    db.write(|tx| {
        tx.execute(
            "INSERT INTO folders (path, added_at) VALUES (?1, 0)",
            [content.display().to_string()],
        )?;
        let folder = tx.last_insert_rowid();
        for (path, name) in &entries {
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, ?2, ?3, 'text', 1, 1)",
                (folder, path, name),
            )?;
            let id = tx.last_insert_rowid();
            spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0)?;
        }
        Ok(())
    })
    .unwrap();

    let started = Instant::now();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let handlers: Vec<Arc<dyn JobHandler>> = vec![Arc::new(TextHandler::new(db.clone()))];
    let queue = Queue::new(db, handlers, Arc::new(NoBattery), clock).unwrap();
    loop {
        match queue.run_once().unwrap() {
            Step::Idle { next_due: None } => break,
            Step::Idle { next_due: Some(_) } | Step::Paused | Step::Ran { .. } => {}
        }
    }
    (bytes, bigrams, started.elapsed())
}

fn median_worst(mut times: Vec<f64>) -> (f64, f64) {
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (times[times.len() / 2], times[times.len() - 1])
}

fn time_queries(conn: &Connection, queries: &[String]) -> (f64, f64, usize) {
    let mut times = Vec::new();
    let mut hits = 0;
    for query in queries {
        let started = Instant::now();
        let found = search(conn, query, LIMIT, None).unwrap();
        times.push(started.elapsed().as_secs_f64() * 1000.0);
        hits += found.len();
    }
    let (median, worst) = median_worst(times);
    (median, worst, hits / queries.len())
}

/// Times the parts of one search, so the cost can be split: a bare match, a full sort by
/// rank, the sort with a limit as used by the search, and the whole search.
fn profile(conn: &Connection, label: &str, query: &str, expr: &str) {
    let time = |sql: &str| {
        let mut times = Vec::new();
        for _ in 0..5 {
            let started = Instant::now();
            let mut stmt = conn.prepare(sql).unwrap();
            let mut rows = stmt.query([expr]).unwrap();
            while rows.next().unwrap().is_some() {}
            times.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        median_worst(times).0
    };
    let bare = time("SELECT rowid FROM sections_fts WHERE sections_fts MATCH ?1");
    let sorted = time("SELECT rowid FROM sections_fts WHERE sections_fts MATCH ?1 ORDER BY rank");
    let limited = time(
        "SELECT rowid FROM sections_fts WHERE sections_fts MATCH ?1 ORDER BY rank, rowid LIMIT 80",
    );
    let limited_rank =
        time("SELECT rowid FROM sections_fts WHERE sections_fts MATCH ?1 ORDER BY rank LIMIT 80");
    let whole = {
        let mut times = Vec::new();
        for _ in 0..5 {
            let started = Instant::now();
            search(conn, query, LIMIT, None).unwrap();
            times.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        median_worst(times).0
    };
    println!(
        "profile {label:<16} bare match {bare:>7.2} ms | sort all by rank {sorted:>7.2} ms | \
         sort by rank, limit 80 {limited_rank:>7.2} ms | sort by rank, rowid, limit 80 \
         {limited:>7.2} ms | whole search {whole:>7.2} ms"
    );
}

/// One corpus: build it, check the sizes, then time each kind of query.
fn run_corpus(root: &Path, name: &str, words: &[String]) {
    let dir = root.join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("spotcast.db");
    let db = Arc::new(Database::open(&db_path).unwrap());
    let cdf = zipf_cdf(words.len());
    let (text_bytes, bigrams, index_took) = build(&dir, db.clone(), words, &cdf);
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let db_bytes = fs::metadata(&db_path).unwrap().len();
    println!("== corpus {name}: {} words", words.len());
    println!(
        "corpus: {FILES} files, {:.1} MB of text; indexed in {:.1} s",
        text_bytes as f64 / 1e6,
        index_took.as_secs_f64()
    );
    println!(
        "database: {:.1} MB ({:.2} times the text)",
        db_bytes as f64 / 1e6,
        db_bytes as f64 / text_bytes as f64
    );

    let conn = db.reader().unwrap();
    let _ = search(&conn, &words[0], LIMIT, None).unwrap();

    let rare: Vec<String> = (0..QUERIES_PER_KIND)
        .map(|k| words[2000 + k * 150].clone())
        .collect();
    let common: Vec<String> = (0..QUERIES_PER_KIND).map(|k| words[k].clone()).collect();
    let prefix: Vec<String> = (0..QUERIES_PER_KIND)
        .map(|k| words[50 + k][..2].to_string())
        .collect();
    let several: Vec<String> = (0..QUERIES_PER_KIND)
        .map(|k| format!("{} {} {}", words[k], words[k + 1], words[k + 2]))
        .collect();
    let quoted: Vec<String> = bigrams
        .iter()
        .cycle()
        .take(QUERIES_PER_KIND)
        .map(|p| format!("\"{p}\""))
        .collect();
    let common_phrase: Vec<String> = (0..QUERIES_PER_KIND)
        .map(|k| format!("\"{} {}\"", words[k], words[k + 1]))
        .collect();

    println!(
        "{:<22}{:>12}{:>12}{:>10}",
        "query kind", "median ms", "worst ms", "hits"
    );
    let kinds = [
        ("rare word", rare),
        ("very common word", common),
        ("2-letter prefix", prefix.clone()),
        ("three words", several.clone()),
        ("quoted phrase", quoted),
        ("common phrase", common_phrase),
    ];
    for (kind, queries) in &kinds {
        let (median, worst, hits) = time_queries(&conn, queries);
        let verdict = if worst < TARGET_MS {
            ""
        } else {
            "  (over target)"
        };
        println!("{kind:<22}{median:>12.2}{worst:>12.2}{hits:>10}{verdict}");
    }
    profile(
        &conn,
        "2-letter prefix",
        &prefix[0],
        &format!("\"{}\"*", prefix[0]),
    );
    profile(
        &conn,
        "three words",
        &several[0],
        &format!(
            "\"{}\" AND \"{}\" AND \"{}\"*",
            words[0], words[1], words[2]
        ),
    );
    println!(
        "target: worst query under {TARGET_MS} ms for each kind; rows marked over target miss it"
    );
}

#[test]
#[ignore = "timing run; use --release --ignored --nocapture"]
fn search_timing_on_generated_corpora() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench-search");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    run_corpus(&root, "syllable", &syllable_words());
    run_corpus(&root, "natural", &natural_words());
}
