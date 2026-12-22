//! Reads the text of real pictures with the installed OCR model, end to end: a folder of
//! screenshots and photos, switched on, searched by a word from each picture's ground
//! truth, then switched off. Ignored by default: it needs the model and the eval pictures.
//!
//! The pictures are in `eval/data/ocr` (see `eval/run_ocr_benchmark.sh`), or in the folder
//! named by `SPOTCAST_TEST_OCR`. The model is read from `<that folder>/models`, or from
//! `SPOTCAST_MODELS_DIR` if it is set. Then run, on Linux with glibc,
//! `cargo test --release -p spotcast-engine --test real_image_text -- --ignored --nocapture`
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Client, Home, wait_until};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_proto::{Body, ReplyBody};

/// Pictures of each kind taken from the eval sets, enough to see the speed and the recall.
const PER_SET: usize = 10;

fn rss_and_peak_mb() -> (f64, f64) {
    let text = fs::read_to_string("/proc/self/status").unwrap();
    let kb = |name: &str| {
        text.lines()
            .find(|l| l.starts_with(name))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<f64>()
            .unwrap()
            / 1024.0
    };
    (kb("VmRSS:"), kb("VmHWM:"))
}

/// The pictures of one eval set: file name and ground truth, first `PER_SET` of them.
fn set_pictures(data: &Path, set: &str) -> Vec<(PathBuf, String)> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(data.join(set).join("manifest.json")).unwrap()).unwrap();
    manifest["pictures"]
        .as_array()
        .unwrap()
        .iter()
        .take(PER_SET)
        .map(|p| {
            (
                data.join(set).join(p["file"].as_str().unwrap()),
                p["truth"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// A word of the ground truth, long enough to be distinctive: the first one of 7 letters or more.
fn distinctive_word(truth: &str) -> Option<String> {
    truth
        .split(|c: char| !c.is_alphabetic())
        .find(|w| w.chars().count() >= 7)
        .map(|w| w.to_lowercase())
}

#[test]
#[ignore = "needs the OCR model and the eval pictures"]
fn real_pictures_are_read_found_and_forgotten() {
    let data = std::env::var_os("SPOTCAST_TEST_OCR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/data/ocr"));
    let models = std::env::var_os("SPOTCAST_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| data.join("models"));
    if !models.join("ppocr-v6-small").is_dir() || !data.join("screens/manifest.json").is_file() {
        eprintln!("the OCR model or the eval pictures are missing; nothing to do");
        return;
    }
    // As spotcastd does.
    spotcast_platform::memory::return_freed_memory_to_system();

    let home = Home::new();
    let docs = home.docs();
    let mut pictures = set_pictures(&data, "screens");
    pictures.extend(set_pictures(&data, "photos"));
    for (path, _) in &pictures {
        fs::copy(path, docs.join(path.file_name().unwrap())).unwrap();
    }
    let picture_count = pictures.len();

    let (rss_before, _) = rss_and_peak_mb();
    let engine = Engine::start(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(models),
            home_dir: None,
        },
        ShutdownHandle::new(),
    )
    .unwrap();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(picture_count as u64);
    let ReplyBody::Folder { folder } = client.ok(Body::SetFolder {
        path: docs.display().to_string(),
        read_images: true,
    }) else {
        panic!("set_folder did not reply with the folder");
    };
    assert!(folder.read_images);

    let started = Instant::now();
    wait_until("the pictures to be read", Duration::from_secs(900), || {
        let s = client.status();
        s.image_text.waiting == 0 && s.running == 0 && s.waiting + s.retrying == 0
    });
    let read_for = started.elapsed();
    let (rss_loaded, peak) = rss_and_peak_mb();
    let per_minute = picture_count as f64 / read_for.as_secs_f64() * 60.0;
    println!(
        "read {picture_count} pictures in {read_for:?}: {per_minute:.1} pictures per minute; \
         memory before {rss_before:.0} MB, peak {peak:.0} MB, after reading {rss_loaded:.0} MB"
    );

    // Each picture is found by a word of its ground truth.
    let mut found = 0;
    let mut asked = 0;
    for (path, truth) in &pictures {
        let Some(word) = distinctive_word(truth) else {
            continue;
        };
        asked += 1;
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let names = client.search_names(&word);
        if names.contains(&name) {
            found += 1;
        } else {
            println!("not found: {name} by {word:?}");
        }
    }
    println!("found {found} of {asked} pictures by a word of their text");
    assert!(
        found * 2 >= asked,
        "only {found} of {asked} pictures were found"
    );

    // The reader is unloaded a minute after the last picture; memory is measured after that.
    std::thread::sleep(Duration::from_secs(65));
    let (rss_unloaded, _) = rss_and_peak_mb();
    println!("memory after the reader was unloaded: {rss_unloaded:.0} MB");
    if cfg!(target_env = "gnu") {
        assert!(
            rss_unloaded < 150.0,
            "{rss_unloaded:.0} MB left after unloading"
        );
    }

    // Switched off: their text is gone at once.
    let ReplyBody::Folder { folder } = client.ok(Body::SetFolder {
        path: docs.display().to_string(),
        read_images: false,
    }) else {
        panic!("set_folder did not reply with the folder");
    };
    assert!(!folder.read_images);
    let (path, truth) = &pictures[0];
    if let Some(word) = distinctive_word(truth) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            !client.search_names(&word).contains(&name),
            "{name} is still found after switching off"
        );
    }
    engine.stop();
}
