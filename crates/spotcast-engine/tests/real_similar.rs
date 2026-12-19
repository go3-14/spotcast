//! Finds photos like others with the installed SigLIP2 models. Ignored by default: it
//! needs the models and a folder of public photos.
//!
//! Set `SPOTCAST_TEST_COCO` to a folder with `images/`, and `SPOTCAST_MODELS_DIR` if the
//! models are not in the default place. Then run
//! `cargo test --release -p spotcast-engine --test real_similar -- --ignored --nocapture`
#![cfg(unix)]

mod common;

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::{Client, Home, wait_until};
use spotcast_engine::photos::SiglipSource;
use spotcast_engine::query_model::{QueryModel, SiglipTextSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_models::image::{self, codecs::jpeg::JpegEncoder, imageops::FilterType};
use spotcast_proto::{Body, ReplyBody, ResultItem};

/// Public photos used, and how many of them get a smaller and a cropped copy.
const PHOTOS: usize = 100;
const WITH_COPIES: usize = 10;
/// Indexing 120 photos on a CPU takes a while.
const INDEX_WAIT: Duration = Duration::from_secs(900);

/// Copies the first photos, and makes a half-size JPEG and a centre crop of the first few.
/// Returns the original file names, and the names of the two copies of each.
fn prepare(coco: &Path, folder: &Path) -> Vec<(String, Option<(String, String)>)> {
    let mut sources: Vec<PathBuf> = fs::read_dir(coco.join("images"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
        .collect();
    sources.sort();
    sources
        .iter()
        .take(PHOTOS)
        .enumerate()
        .map(|(i, source)| {
            let name = source.file_name().unwrap().to_string_lossy().into_owned();
            fs::copy(source, folder.join(&name)).unwrap();
            if i >= WITH_COPIES {
                return (name, None);
            }
            let img = image::open(source).unwrap();
            let stem = name.trim_end_matches(".jpg").to_string();
            let half_name = format!("{stem}_half.jpg");
            let half = img
                .resize(img.width() / 2, img.height() / 2, FilterType::Triangle)
                .to_rgb8();
            let out = BufWriter::new(File::create(folder.join(&half_name)).unwrap());
            half.write_with_encoder(JpegEncoder::new_with_quality(out, 60))
                .unwrap();
            let (w, h) = (img.width(), img.height());
            let crop_name = format!("{stem}_crop.png");
            img.crop_imm(w / 10, h / 10, w * 4 / 5, h * 4 / 5)
                .save(folder.join(&crop_name))
                .unwrap();
            (name, Some((half_name, crop_name)))
        })
        .collect()
}

fn names(photos: &[ResultItem]) -> Vec<&str> {
    photos.iter().map(|p| p.name.as_str()).collect()
}

#[test]
#[ignore = "needs the SigLIP2 models and SPOTCAST_TEST_COCO"]
fn a_copy_and_a_crop_of_a_photo_are_its_nearest_neighbours() {
    let Some(coco) = std::env::var_os("SPOTCAST_TEST_COCO").map(PathBuf::from) else {
        eprintln!("SPOTCAST_TEST_COCO is not set; nothing to do");
        return;
    };
    let home = Home::new();
    let folder = home.docs();
    let copies = prepare(&coco, &folder);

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
        query_model,
        spotcast_engine::apps::fixed_apps(Vec::new()),
    )
    .unwrap();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);
    let expected = PHOTOS + WITH_COPIES * 2;
    wait_until("the photos to be indexed", INDEX_WAIT, || {
        let s = client.status();
        s.photos.indexed as usize == expected && s.photos.waiting == 0
    });

    for (original, pair) in copies.iter().take(WITH_COPIES) {
        let (half, crop) = pair.as_ref().unwrap();
        let path = folder.join(original);
        let reply = client
            .request(Body::Similar {
                path: path.display().to_string(),
                limit: 10,
            })
            .pop()
            .unwrap();
        let ReplyBody::Results { photos, .. } = reply.body else {
            panic!("not a result")
        };
        let first_two = &names(&photos)[..2];
        assert!(
            first_two.contains(&half.as_str()) && first_two.contains(&crop.as_str()),
            "{original}: the first two were {first_two:?}"
        );
    }
    engine.stop();
}
