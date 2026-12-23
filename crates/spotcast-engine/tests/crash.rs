//! Kills the engine while it indexes, again and again, changing the tree meanwhile, and
//! checks that the index ends up as that of an engine that was never stopped.
//!
//! `SPOTCAST_CRASH_SEED` repeats a run and `SPOTCAST_CRASH_ROUNDS` sets how many kills it
//! has. PDFs are part of the tree when `SPOTCAST_MODELS_DIR` holds the PDF library.
#![cfg(unix)]

mod common;
mod crash_common;

use std::path::Path;
use std::time::{Duration, Instant};

use crash_common::dump::{assert_same, assert_sound, dump};
use crash_common::engine::{Data, Helper, choose_folder, index_all, pdf_library};
use crash_common::tree::Tree;
use crash_common::{Rng, env_number};
use rusqlite::Connection;

/// Not a real test: the engine process of the tests below.
#[test]
fn helper_process() {
    crash_common::engine::run_if_helper();
}

const ROUNDS: u64 = 24;
/// The first kills land while an old database is brought up to date.
const MIGRATION_KILLS: u64 = 3;
/// What the engine says of a job that used all its attempts in crashes.
const STOPPED: &str = "the engine stopped while working on this file";

const V1: &str = include_str!("../../spotcast-core/src/db/migrations/0001_initial.sql");

/// A database of the first version with the folder already chosen.
fn old_database(data: &Data, docs: &Path) {
    std::fs::create_dir_all(&data.dir).unwrap();
    let conn = Connection::open(data.db()).unwrap();
    conn.execute_batch(V1).unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    conn.execute(
        "INSERT INTO folders (path, added_at) VALUES (?1, 0)",
        [docs.to_str().unwrap()],
    )
    .unwrap();
}

fn number(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0)
}

/// Where a kill lands.
#[derive(Debug, Clone, Copy)]
enum Kill {
    /// Some milliseconds after the process starts: in the middle of start.
    Starting(u64),
    /// Some milliseconds after it answers.
    Answering(u64),
    /// After this many more rows of one table: during the scan, text or embedding.
    Progress(&'static str, i64),
    /// Some milliseconds after SIGTERM: during stop.
    Stopping(u64, u64),
}

const TABLES: &[&str] = &[
    "files",
    "sections",
    "passages",
    "passage_vectors",
    "image_vectors",
    "image_text",
    "scanned_pages WHERE engine IS NOT NULL",
];

fn choose(rng: &mut Rng) -> Kill {
    match rng.below(10) {
        0 => Kill::Starting(rng.below(60)),
        1 => Kill::Answering(rng.below(40)),
        2 => Kill::Answering(rng.below(700)),
        3 => Kill::Stopping(rng.below(300), rng.below(30)),
        _ => Kill::Progress(rng.pick(TABLES), 1 + rng.below(40) as i64),
    }
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Waits for the point of the kill, then kills. Sometimes the tree changes while the
/// engine still runs.
fn kill_at(kill: Kill, data: &Data, helper: &mut Helper, tree: &mut Tree, rng: &mut Rng) {
    if let Kill::Starting(ms) = kill {
        pause(ms);
        helper.kill();
        return;
    }
    let Some(mut client) = helper.client(&data.socket()) else {
        panic!("the engine ended on its own");
    };
    choose_folder(&mut client, &tree.root);
    for _ in 0..rng.below(3) {
        tree.change(rng);
    }
    match kill {
        Kill::Starting(_) => {}
        Kill::Answering(ms) => pause(ms),
        Kill::Progress(table, more) => {
            let conn = Connection::open(data.db()).unwrap();
            let sql = format!("SELECT count(*) FROM {table}");
            let wanted = number(&conn, &sql) + more;
            // Gives up if there is nothing of this kind left to do.
            let start = Instant::now();
            while number(&conn, &sql) < wanted && start.elapsed() < Duration::from_millis(600) {
                pause(1);
            }
        }
        Kill::Stopping(work, ms) => {
            pause(work);
            helper.term();
            pause(ms);
        }
    }
    helper.kill();
}

/// Like `retries_are_due`, and does now what the next start would do with the job that was
/// in work, without its wait of up to ten minutes.
fn recovery_is_due(data: &Data) {
    let conn = Connection::open(data.db()).unwrap();
    conn.execute(
        "UPDATE jobs SET state = 'queued' WHERE state = 'running' AND attempts < 4",
        [],
    )
    .unwrap();
    retries_are_due(data);
}

/// Renames files that still have a job waiting, so the job finds its path gone.
fn move_what_waits(data: &Data, tree: &mut Tree, rng: &mut Rng) {
    let conn = Connection::open(data.db()).unwrap();
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT f.path FROM jobs j JOIN files f ON f.id = j.file_id ORDER BY f.path",
    ) else {
        return;
    };
    let paths: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for _ in 0..3.min(paths.len()) {
        tree.rename(Path::new(rng.pick(&paths)), rng);
    }
}

/// One line on how far the killed engine had got.
fn state(data: &Data) -> String {
    let Ok(conn) = Connection::open(data.db()) else {
        return "no database".into();
    };
    let count = |sql: &str| number(&conn, sql);
    format!(
        "version {} files {} jobs {} running {} vectors {}",
        count("PRAGMA user_version"),
        count("SELECT count(*) FROM files"),
        count("SELECT count(*) FROM jobs"),
        count("SELECT count(*) FROM jobs WHERE state = 'running'"),
        count("SELECT count(*) FROM passage_vectors"),
    )
}

/// Time passes: what waits for a retry is due now.
fn retries_are_due(data: &Data) {
    let conn = Connection::open(data.db()).unwrap();
    // The table may not be there yet, if the kill came before the first migration.
    let _ = conn.execute("UPDATE jobs SET not_before = 0 WHERE state = 'queued'", []);
}

fn crash_run(seed: u64, rounds: u64) {
    let rng = &mut Rng(seed);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let docs = root.join("docs");
    let pdfs = pdf_library().is_some();
    let mut tree = Tree::create(&docs, rng, 260, pdfs);

    let crashed = Data {
        dir: root.join("crashed"),
        delay_ms: 2,
    };
    old_database(&crashed, &docs);
    let started = Instant::now();
    for round in 0..rounds {
        let kill = if round < MIGRATION_KILLS {
            Kill::Starting(rng.below(8))
        } else {
            choose(rng)
        };
        let mut helper = crashed.spawn();
        kill_at(kill, &crashed, &mut helper, &mut tree, rng);
        crashed.assert_no_panic();
        if std::env::var_os("SPOTCAST_CRASH_VERBOSE").is_some() {
            eprintln!("round {round}: {kill:?} {}", state(&crashed));
        }
        if rng.below(3) == 0 {
            move_what_waits(&crashed, &mut tree, rng);
        }
        for _ in 0..rng.below(4) {
            tree.change(rng);
        }
        if rng.below(2) == 0 {
            retries_are_due(&crashed);
        }
    }
    let killed_in = started.elapsed();

    recovery_is_due(&crashed);
    let mut helper = crashed.spawn();
    let mut client = helper.client(&crashed.socket()).expect("the engine ended");
    choose_folder(&mut client, &docs);
    index_all(&crashed, &mut client, &docs);
    // A job that was in work during four kills is failed although its file is fine.
    let unlucky = number(
        &Connection::open(crashed.db()).unwrap(),
        &format!("SELECT count(*) FROM jobs WHERE last_error = '{STOPPED}'"),
    );
    if unlucky > 0 {
        client.ok(spotcast_proto::Body::RetryFailed);
        index_all(&crashed, &mut client, &docs);
    }
    let found = searches(&mut client);
    helper.stop();
    crashed.assert_no_panic();

    let fresh = Data {
        dir: root.join("fresh"),
        delay_ms: 0,
    };
    let mut helper = fresh.spawn();
    let mut client = helper.client(&fresh.socket()).expect("the engine ended");
    choose_folder(&mut client, &docs);
    index_all(&fresh, &mut client, &docs);
    let expected = searches(&mut client);
    helper.stop();

    let context = format!("seed {seed}, rounds {rounds}");
    assert_sound(&crashed.db());
    assert_same(&dump(&crashed.db()), &dump(&fresh.db()), &context);
    assert_eq!(found, expected, "{context}: searches differ");
    let hits: usize = found.iter().map(Vec::len).sum();
    assert!(hits > 0, "{context}: the searches found nothing to compare");
    eprintln!(
        "{context}: {} files, {rounds} kills in {killed_in:?}, {unlucky} healthy jobs failed by kills, pdfs {pdfs}",
        tree.files().len()
    );
}

/// The paths each search finds. The filters keep every list short of the limits, which
/// cut ties by row id.
fn searches(client: &mut common::Client) -> Vec<Vec<String>> {
    [
        "harbour type:docx",
        "granite orchard type:markdown",
        "\"meadow\" type:presentation",
        "picture words cedar type:image",
        "renamed",
        "compass type:pdf",
    ]
    .iter()
    // Without the library the tree has no PDF.
    .filter(|query| pdf_library().is_some() || !query.ends_with("type:pdf"))
    .map(|query| {
        let mut names: Vec<String> = client
            .search_limited(query, 200)
            .into_iter()
            // Meaning ties are cut by path or id, so only the other hits must agree.
            .filter(|item| item.reason != spotcast_proto::Reason::Meaning)
            .map(|item| item.path)
            .collect();
        names.sort();
        names
    })
    .collect::<Vec<Vec<String>>>()
}

#[test]
fn an_engine_killed_again_and_again_ends_with_the_same_index() {
    let seed = env_number("SPOTCAST_CRASH_SEED").unwrap_or(1);
    let rounds = env_number("SPOTCAST_CRASH_ROUNDS").unwrap_or(ROUNDS);
    // Shown by the test harness when the run fails.
    eprintln!("seed {seed}, rounds {rounds}");
    crash_run(seed, rounds);
}

#[test]
fn a_clean_stop_uses_up_no_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let docs = root.join("docs");
    Tree::create(&docs, &mut Rng(2), 80, false);
    let data = Data {
        dir: root.join("data"),
        delay_ms: 60,
    };
    for _ in 0..5 {
        let mut helper = data.spawn();
        let mut client = helper.client(&data.socket()).expect("the engine ended");
        choose_folder(&mut client, &docs);
        let conn = Connection::open(data.db()).unwrap();
        common::wait_until("a job to be in work", common::WAIT, || {
            number(&conn, "SELECT count(*) FROM jobs WHERE state = 'running'") > 0
        });
        helper.stop();
        assert_eq!(
            number(&conn, "SELECT count(*) FROM jobs WHERE state = 'running'"),
            0
        );
        assert_eq!(
            // A broken file is marked failed after its one try; that is not the stop's doing.
            number(
                &conn,
                "SELECT count(*) FROM jobs WHERE state <> 'failed' AND attempts > 0"
            ),
            0
        );
        assert!(!data.dir.join("engine.running").exists());
    }
}

/// `systemctl stop`, and Ctrl-C in a terminal, signal the PDF reader child too. If it died
/// of that, its file would be marked as one that cannot be read.
#[test]
fn the_pdf_reader_child_outlives_the_stop_signals() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new(env!("CARGO_BIN_EXE_spotcastd"))
        .args(["--read-pdf", "no-library-here"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Waits until it has said what it does on SIGTERM (bit 15 of the caught signals), or
    // long enough that it never will.
    let started = Instant::now();
    let catches = || {
        let status = std::fs::read_to_string(format!("/proc/{}/status", child.id()));
        status.ok().is_some_and(|s| {
            s.lines()
                .filter_map(|l| l.strip_prefix("SigCgt:"))
                .filter_map(|mask| u64::from_str_radix(mask.trim(), 16).ok())
                .any(|mask| mask & (1 << 14) != 0)
        })
    };
    while !catches() && started.elapsed() < Duration::from_secs(2) {
        pause(5);
    }
    for signal in ["-TERM", "-INT"] {
        let sent = Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
    }
    pause(50);
    let _ = child.stdin.take().unwrap().write_all(b"some.pdf\n");
    let out = child.wait_with_output().unwrap();
    // It went on to its own answer: the library in this test does not exist.
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("library"),
        "the child gave no answer: {:?}",
        out.status
    );
}
