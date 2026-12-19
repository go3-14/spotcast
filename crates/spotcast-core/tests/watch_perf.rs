//! A measurement of the real watcher on a large tree. Run it by hand:
//! `cargo test --release -p spotcast-core --test watch_perf -- --ignored --nocapture`

mod watch_common;

use std::fs;
use std::time::{Duration, Instant};

use spotcast_core::watch::WatchOptions;
use watch_common::{Harness, wait_for};

/// Resident memory of this process in KiB, and its CPU time in clock ticks.
fn process_numbers() -> Option<(u64, u64)> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let rss = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let stat = fs::read_to_string("/proc/self/stat").ok()?;
    let after_name = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_name.split_whitespace().collect();
    let cpu = fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
    Some((rss, cpu))
}

#[test]
#[ignore = "measurement; needs Linux and a release build"]
fn five_thousand_folders_and_fifty_thousand_files() {
    let h = Harness::new();
    for dir in 0..5_000 {
        for file in 0..10 {
            h.write(&format!("g{}/d{dir}/f{file}.txt", dir % 50), "x");
        }
    }
    let scan_start = Instant::now();
    h.full_scan();
    println!("first scan: {:?}", scan_start.elapsed());
    let again = Instant::now();
    h.full_scan();
    let plain_rescan = again.elapsed();
    println!("rescan with nothing changed: {plain_rescan:?}");

    let before = process_numbers();
    let start = Instant::now();
    let watcher = h.start(WatchOptions::default());
    // 5,000 folders, 50 groups and the chosen folder.
    wait_for("all watches", || watcher.status().watched >= 5_051);
    let placed = start.elapsed();
    println!(
        "start to every watch placed: {placed:?} (of which a plain rescan is about {plain_rescan:?})"
    );
    wait_for("the scan to end", || !watcher.status().scanning);
    let after = process_numbers();
    println!("memory (KiB) before and after: {before:?} {after:?}");

    let change = Instant::now();
    h.write("g7/d7/new.txt", "new");
    wait_for("a change in the database", || h.has("g7/d7/new.txt"));
    println!("change to database: {:?}", change.elapsed());

    let idle_from = process_numbers();
    std::thread::sleep(Duration::from_secs(10));
    let idle_to = process_numbers();
    if let (Some((_, from)), Some((_, to))) = (idle_from, idle_to) {
        println!(
            "cpu over 10 idle seconds: {} ticks of 100 per second",
            to - from
        );
    }
    watcher.stop();
}
