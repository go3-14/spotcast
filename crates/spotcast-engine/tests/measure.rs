//! Measurements through the socket with a big index. Run in release mode:
//! `cargo test --release -p spotcast-engine --test measure -- --ignored --nocapture`
#![cfg(unix)]

mod common;

use std::fs;
use std::time::{Duration, Instant};

use common::{Client, Home, WAIT};
use spotcast_proto::{Body, ReplyBody};

const FILES: usize = 100_000;
const WITH_TEXT: usize = 20_000;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn make_files(root: &std::path::Path) {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let words: Vec<String> = (0..3000).map(|i| format!("word{}x{}", i, i % 97)).collect();
    for i in 0..FILES {
        let dir = root.join(format!("dir{:03}", i % 200));
        if i < 200 {
            fs::create_dir_all(&dir).unwrap();
        }
        if i < WITH_TEXT {
            let mut text = String::new();
            for line in 0..30 {
                for _ in 0..8 {
                    text.push_str(&words[(rng.next() % 3000) as usize]);
                    text.push(' ');
                }
                if line == 10 {
                    text.push_str(&format!("uniquetoken{i} "));
                }
                text.push('\n');
            }
            fs::write(dir.join(format!("report-{i:05}.txt")), text).unwrap();
        } else {
            fs::write(dir.join(format!("data-{i:06}.dat")), b"x").unwrap();
        }
    }
}

fn rss_mb(pid: u32) -> f64 {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let kb: f64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap();
    kb / 1024.0
}

fn median_and_worst(mut times: Vec<Duration>) -> (Duration, Duration) {
    times.sort();
    (times[times.len() / 2], *times.last().unwrap())
}

fn timed_search(client: &mut Client, query: &str) -> (Duration, Duration) {
    let started = Instant::now();
    let id = client.send(Body::Search {
        query: query.to_string(),
        limit: 50,
        photos: true,
        apps: false,
    });
    let first = client.read();
    let first_at = started.elapsed();
    assert_eq!(first.id, id);
    let mut last = first;
    while !matches!(last.body, ReplyBody::Results { complete: true, .. }) {
        last = client.read();
    }
    (first_at, started.elapsed())
}

#[test]
#[ignore = "measurement: needs release mode and a minute or two"]
fn big_index_measurements() {
    let home = Home::new();
    let docs = home.docs();
    let made = Instant::now();
    make_files(&docs);
    println!("made {FILES} files in {:?}", made.elapsed());

    let mut daemon = home.start();
    let mut client = Client::connect(&home.socket());
    let indexing = Instant::now();
    client.add_folder(&docs);
    client.wait_indexed(FILES as u64);
    println!("indexed in {:?}", indexing.elapsed());

    let queries: Vec<(&str, Vec<String>)> = vec![
        (
            "name, rare",
            (0..20).map(|i| format!("report-{:05}", i * 997)).collect(),
        ),
        (
            "name, common",
            vec!["report".into(), "data".into(), "dir1".into(), "txt".into()],
        ),
        ("name, one letter", vec!["a".into(), "r".into(), "d".into()]),
        ("name, misspelt", vec!["reprot 123".into(), "daat 4".into()]),
        (
            "contents, rare word",
            (0..20).map(|i| format!("uniquetoken{}", i * 991)).collect(),
        ),
        (
            "contents, common word",
            vec!["word5x5".into(), "word12x12 word77x77".into()],
        ),
        ("contents, phrase", vec!["\"word5x5 word9x9\"".into()]),
    ];
    for (label, list) in &queries {
        let mut firsts = Vec::new();
        let mut finals = Vec::new();
        for _ in 0..3 {
            for q in list {
                let (first, last) = timed_search(&mut client, q);
                firsts.push(first);
                finals.push(last);
            }
        }
        let (fm, fw) = median_and_worst(firsts);
        let (lm, lw) = median_and_worst(finals);
        println!(
            "{label:24} first: median {fm:?} worst {fw:?}   final: median {lm:?} worst {lw:?}"
        );
    }

    std::thread::sleep(Duration::from_secs(2));
    println!("idle memory: {:.0} MB (RSS)", rss_mb(daemon.pid()));

    // Start time with a full database: until the engine answers.
    client.ok(Body::Shutdown);
    daemon.wait_exit(Duration::from_secs(10));
    let started = Instant::now();
    let _again = home.start();
    println!(
        "start with a full database: {:?} until it answers",
        started.elapsed()
    );
    let mut client = Client::connect(&home.socket());
    let (first, last) = timed_search(&mut client, "report-00042");
    println!("first search after start: first {first:?}, final {last:?}");
    let _ = WAIT;
}
