//! Indexes a folder of photos with the installed SigLIP2 model and prints the speed and
//! the memory use. Ignored by default: it needs the model and a folder of photos.
//!
//! Run with `SPOTCAST_TEST_PHOTOS=<folder>` (and `SPOTCAST_MODELS_DIR` if the models
//! are not in the default place):
//! `cargo test --release -p spotcast-engine --test real_model -- --ignored --nocapture`

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use spotcast_core::photos as core_photos;
use spotcast_core::queue::{JobHandler, Queue, Step};
use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::{Database, PowerSource, SystemClock, folders};
use spotcast_engine::photos::{MODEL_KEY, PhotoHandler, SiglipSource, UNLOAD_AFTER};

struct NoBattery;

impl PowerSource for NoBattery {
    fn on_battery(&self) -> bool {
        false
    }
}

/// A value from `/proc/self/status`, in megabytes. None off Linux.
fn status_mb(field: &str) -> Option<f64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = text.lines().find(|l| l.starts_with(field))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

fn show(label: &str, value: Option<f64>) -> String {
    value.map_or_else(
        || format!("{label}: not measured"),
        |mb| format!("{label}: {mb:.0} MB"),
    )
}

#[test]
#[ignore = "needs the SigLIP2 model and SPOTCAST_TEST_PHOTOS"]
fn index_a_folder_of_photos_with_the_real_model() {
    let Some(photos) = std::env::var_os("SPOTCAST_TEST_PHOTOS") else {
        eprintln!("SPOTCAST_TEST_PHOTOS is not set; nothing to do");
        return;
    };
    // As spotcastd does, before any thread starts.
    spotcast_platform::memory::return_freed_memory_to_system();
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    let folder = db
        .write(|tx| folders::add(tx, std::path::Path::new(&photos)))
        .unwrap();
    let scanner = Scanner::new(db.clone(), Arc::new(()));
    let cancel = AtomicBool::new(false);
    scanner
        .scan_folder(&folder, &ScanOptions::default(), &cancel)
        .unwrap();

    let rss_before = status_mb("VmRSS:");
    let handler = Arc::new(PhotoHandler::new(
        db.clone(),
        Arc::new(SiglipSource::new(None)),
        UNLOAD_AFTER,
    ));
    let queue = Queue::new(
        db.clone(),
        vec![handler.clone()],
        Arc::new(NoBattery),
        Arc::new(SystemClock),
    )
    .unwrap();

    let started = Instant::now();
    while let Step::Ran { .. } = queue.run_once().unwrap() {}
    let took = started.elapsed().as_secs_f64();
    // VmHWM is the highest RSS the process has had, which is the peak while indexing.
    let peak_seen = status_mb("VmHWM:");
    let rss_indexing = status_mb("VmRSS:");

    let conn = db.reader().unwrap();
    let indexed = core_photos::count(&conn, MODEL_KEY).unwrap();
    let failed: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE state = 'failed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    assert!(
        handler.model_loaded(),
        "the model is loaded while photos are indexed"
    );

    handler.idle(std::time::Duration::MAX);
    let rss_after_unload = status_mb("VmRSS:");

    println!("photos indexed: {indexed}, failed: {failed}");
    println!(
        "time: {took:.1} s, speed: {:.2} photos per second",
        indexed as f64 / took.max(1e-9)
    );
    println!("{}", show("RSS before", rss_before));
    println!(
        "{}",
        show("peak RSS while indexing (high-water mark)", peak_seen)
    );
    println!("{}", show("RSS at the end of indexing", rss_indexing));
    println!(
        "{}",
        show("RSS after the model is unloaded", rss_after_unload)
    );
    assert!(!handler.model_loaded());
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        let after = rss_after_unload.expect("RSS is readable on Linux");
        assert!(
            after < 150.0,
            "RSS after unloading is {after:.0} MB, expected under 150 MB"
        );
    }
}
