//! Searches photos with the installed SigLIP2 models: recall, speed and memory.
//! Ignored by default: it needs the models and a folder of public photos with captions.
//!
//! Set `SPOTCAST_TEST_COCO` to a folder with `images/` and `queries.json` (a list of
//! `{"image": file name, "query": caption}`), and `SPOTCAST_MODELS_DIR` if the models are
//! not in the default place. Then run
//! `cargo test --release -p spotcast-engine --test real_photo_search -- --ignored --nocapture`
#![cfg(target_os = "linux")]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::{Client, Home, WAIT, wait_until};
use spotcast_core::photos as core_photos;
use spotcast_core::queue::{Queue, Step};
use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::{Database, PowerSource, SystemClock, folders};
use spotcast_engine::photo_index::PhotoIndex;
use spotcast_engine::photos::{MODEL_KEY, PhotoHandler, SiglipSource, UNLOAD_AFTER};
use spotcast_engine::query_model::{QueryModel, SiglipTextSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_proto::{Body, Reply, ReplyBody};

struct NoBattery;

impl PowerSource for NoBattery {
    fn on_battery(&self) -> bool {
        false
    }
}

fn rss_mb() -> f64 {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<f64>()
        .unwrap()
        / 1024.0
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn summary(label: &str, mut times: Vec<Duration>) {
    times.sort();
    println!(
        "{label}: median {:?}, 95% {:?}, worst {:?}",
        percentile(&times, 0.5),
        percentile(&times, 0.95),
        times.last().unwrap()
    );
}

/// Indexes the photos with the real photo model, the way the engine's queue does.
fn index_photos(data: &Path, photos: &Path) {
    let db = Arc::new(Database::open(&data.join("spotcast.db")).unwrap());
    let folder = db.write(|tx| folders::add(tx, photos)).unwrap();
    Scanner::new(db.clone(), Arc::new(()))
        .scan_folder(&folder, &ScanOptions::default(), &AtomicBool::new(false))
        .unwrap();
    let handler = Arc::new(PhotoHandler::new(
        db.clone(),
        Arc::new(SiglipSource::new(None)),
        UNLOAD_AFTER,
    ));
    let queue = Queue::new(
        db.clone(),
        vec![handler],
        Arc::new(NoBattery),
        Arc::new(SystemClock),
    )
    .unwrap();
    let started = Instant::now();
    while let Step::Ran { .. } = queue.run_once().unwrap() {}
    let conn = db.reader().unwrap();
    println!(
        "indexed {} photos in {:?}",
        core_photos::count(&conn, MODEL_KEY).unwrap(),
        started.elapsed()
    );
}

fn timed_search(client: &mut Client, query: &str) -> (Vec<Duration>, Reply) {
    let started = Instant::now();
    let id = client.send(Body::Search {
        query: query.to_string(),
        limit: 50,
        photos: true,
        apps: false,
    });
    let mut times = Vec::new();
    loop {
        let reply = client.read();
        assert_eq!(reply.id, id);
        times.push(started.elapsed());
        if matches!(reply.body, ReplyBody::Results { complete: true, .. }) {
            return (times, reply);
        }
    }
}

#[test]
#[ignore = "needs the SigLIP2 models and SPOTCAST_TEST_COCO"]
fn recall_speed_and_memory_with_the_real_models() {
    let Some(coco) = std::env::var_os("SPOTCAST_TEST_COCO").map(PathBuf::from) else {
        eprintln!("SPOTCAST_TEST_COCO is not set; nothing to do");
        return;
    };
    // As spotcastd does.
    spotcast_platform::memory::return_freed_memory_to_system();
    let captions: Vec<(String, String)> = serde_json::from_slice::<Vec<serde_json::Value>>(
        &std::fs::read(coco.join("queries.json")).unwrap(),
    )
    .unwrap()
    .iter()
    .map(|r| {
        (
            r["image"].as_str().unwrap().to_string(),
            r["query"].as_str().unwrap().to_string(),
        )
    })
    .collect();

    let home = Home::new();
    std::fs::create_dir_all(home.data()).unwrap();
    index_photos(&home.data(), &coco.join("images"));

    let query_model = Arc::new(QueryModel::new(
        Arc::new(SiglipTextSource::new(None)),
        Duration::from_secs(4),
    ));
    let engine = Engine::start_with_sources(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: None,
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(SiglipSource::new(None)),
        query_model.clone(),
        spotcast_engine::apps::fixed_apps(Vec::new()),
    )
    .unwrap();
    let mut client = Client::connect(&home.socket());
    wait_until("the engine to settle", WAIT, || {
        let s = client.status();
        s.photos.indexed as usize == captions.len() && !s.scanning && s.waiting == 0
    });
    std::thread::sleep(Duration::from_secs(2));

    // Memory: nothing loaded, the text model loaded, and unloaded again.
    let rss_before = rss_mb();
    let (first_times, first) = timed_search(&mut client, &captions[0].1);
    let rss_loaded = rss_mb();
    assert!(query_model.is_loaded());
    println!("first search after a start, time to each reply: {first_times:?}");
    let ReplyBody::Results { photos, .. } = first.body else {
        panic!()
    };
    println!("  it found {} photos", photos.len());
    wait_until("the text model to unload", Duration::from_secs(60), || {
        !query_model.is_loaded()
    });
    std::thread::sleep(Duration::from_millis(500));
    let rss_after = rss_mb();
    println!(
        "memory: before loading {rss_before:.0} MB, text model loaded {rss_loaded:.0} MB, \
         after unloading {rss_after:.0} MB"
    );
    if cfg!(target_env = "gnu") {
        assert!(rss_after < 150.0, "{rss_after:.0} MB left after unloading");
    }

    // Recall at 10 through the socket, with the minimum score.
    let mut hit10 = 0;
    let mut hit10_ranked_by_name = 0;
    let mut no_photo_search = 0;
    let mut first_reply = Vec::new();
    let mut second_reply = Vec::new();
    let mut final_reply = Vec::new();
    for (image, caption) in &captions {
        let (times, reply) = timed_search(&mut client, caption);
        let ReplyBody::Results { photos, .. } = reply.body else {
            panic!()
        };
        if times.len() < 3 {
            no_photo_search += 1;
        } else {
            second_reply.push(times[1]);
        }
        first_reply.push(times[0]);
        final_reply.push(*times.last().unwrap());
        if photos.iter().take(10).any(|p| &p.name == image) {
            hit10 += 1;
        }
        if photos.iter().any(|p| &p.name == image) {
            hit10_ranked_by_name += 1;
        }
    }
    let n = captions.len() as f64;
    println!(
        "recall@10 with the minimum score (through the socket): {:.1}% ({hit10} of {})",
        100.0 * f64::from(hit10) / n,
        captions.len()
    );
    println!(
        "  own photo anywhere in the shown list: {hit10_ranked_by_name}; searches that skipped photos: {no_photo_search}"
    );
    summary("time to the first reply (names)", first_reply);
    summary(
        "time to the second reply (names with contents)",
        second_reply,
    );
    summary("time to the final reply", final_reply);

    // Recall at 10 without the minimum score, with the same code but another cut-off.
    let db = Database::open(&home.data().join("spotcast.db")).unwrap();
    let conn = db.reader().unwrap();
    let index = PhotoIndex::new(MODEL_KEY);
    index.refresh(&conn).unwrap();
    let names: std::collections::HashMap<i64, String> = {
        let mut map = std::collections::HashMap::new();
        spotcast_core::files::for_each(&conn, |f| {
            map.insert(f.id, f.name);
        })
        .unwrap();
        map
    };
    let mut hit10_all = 0;
    for (image, caption) in &captions {
        let vector = query_model.embed(caption, &|| false).unwrap().unwrap();
        let hits = index
            .search(&conn, &vector, 10, f32::MIN, None, None, &|| false)
            .unwrap();
        if hits.iter().any(|h| names.get(&h.file.id) == Some(image)) {
            hit10_all += 1;
        }
    }
    println!(
        "recall@10 without the minimum score: {:.1}% ({hit10_all} of {})",
        100.0 * f64::from(hit10_all) / n,
        captions.len()
    );
    assert!(f64::from(hit10_all) / n >= 0.929);
    assert!(f64::from(hit10) / n >= 0.929);
    engine.stop();
}
