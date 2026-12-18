//! Runs the real `spotcast` binary. Only the `#[ignore]` test needs the models.

use std::path::Path;
use std::process::{Command, Output};

fn spotcast(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_spotcast"))
        .args(args)
        .output()
        .expect("failed to run spotcast")
}

fn write_raw_png(path: &Path, w: u32, h: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) {
    let pixel = &pixel;
    let raw: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).flat_map(move |x| pixel(x, y)))
        .collect();
    spotcast_models::RgbImage::from_raw(w, h, raw)
        .unwrap()
        .save(path)
        .unwrap();
}

#[test]
fn search_without_an_index_fails_with_advice() {
    let tmp = tempfile::tempdir().unwrap();
    let index = tmp.path().join("missing.db");
    let out = spotcast(&[
        "photos",
        "search",
        "red",
        "--index",
        index.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("spotcast photos index"), "{stderr}");
    assert!(!index.exists(), "search must not create the index");
}

#[test]
fn empty_search_text_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let index = tmp.path().join("index.db");
    let out = spotcast(&[
        "photos",
        "search",
        "   ",
        "--index",
        index.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
}

#[test]
fn indexing_an_empty_folder_needs_no_model() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("notes.txt"), "not a photo").unwrap();
    let index = tmp.path().join("index.db");
    let out = spotcast(&[
        "photos",
        "index",
        folder.to_str().unwrap(),
        "--index",
        index.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("new 0"), "{stderr}");
    assert!(
        !stderr.contains("Checking the"),
        "no model should be touched: {stderr}"
    );
}

#[test]
fn search_of_an_empty_index_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let index = tmp.path().join("index.db");
    let index_arg = index.to_str().unwrap();
    let indexed = spotcast(&[
        "photos",
        "index",
        folder.to_str().unwrap(),
        "--index",
        index_arg,
    ]);
    assert!(indexed.status.success());
    let out = spotcast(&["photos", "search", "red", "--index", index_arg]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("is empty"));
}

#[test]
fn version_flag_still_prints_the_version() {
    let out = spotcast(&["--version"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("spotcast {}", env!("CARGO_PKG_VERSION"))
    );
}

/// Uses the defaults: siglip2 photos at full precision and int8 text. Needs those
/// model files, which are downloaded on first use, and the `SPOTCAST_MODELS_DIR`
/// folder or the default models folder. Run with
/// `cargo test -p spotcast-cli -- --ignored`.
#[test]
#[ignore]
fn siglip2_ranks_the_matching_picture_first() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    write_raw_png(&folder.join("red.png"), 64, 64, |_, _| [255, 0, 0]);
    write_raw_png(&folder.join("stripes.png"), 64, 64, |x, _| {
        if (x / 8) % 2 == 0 {
            [0, 0, 0]
        } else {
            [255, 255, 255]
        }
    });
    let index = tmp.path().join("index.db");
    let index_arg = index.to_str().unwrap();
    let folder_arg = folder.to_str().unwrap();

    let first = spotcast(&["photos", "index", folder_arg, "--index", index_arg]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let second = spotcast(&["photos", "index", folder_arg, "--index", index_arg]);
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("unchanged 2"));

    for (query, expected) in [
        ("a solid red picture", "red.png"),
        ("black and white stripes", "stripes.png"),
    ] {
        let out = spotcast(&[
            "photos", "search", query, "--json", "--limit", "2", "--index", index_arg,
        ]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let hits: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let top = hits[0]["path"].as_str().unwrap();
        assert!(top.ends_with(expected), "{query}: top hit was {top}");
    }
}

#[test]
fn the_old_precision_flag_is_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let index = tmp.path().join("index.db");
    let out = spotcast(&[
        "photos",
        "search",
        "red",
        "--precision",
        "int8",
        "--index",
        index.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--precision"));
}

#[test]
fn int8_siglip2_photos_print_one_warning_line() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let index = tmp.path().join("index.db");
    let out = spotcast(&[
        "photos",
        "index",
        folder.to_str().unwrap(),
        "--photo-precision",
        "int8",
        "--index",
        index.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("warning: siglip2 with int8 photos"))
        .collect();
    assert_eq!(warnings.len(), 1, "{stderr}");
    assert!(warnings[0].contains("finds far fewer correct photos"));
}
