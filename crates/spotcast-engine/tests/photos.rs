//! Photos from start to finish, in process, with a fake model.
#![cfg(unix)]

mod common;

use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Client, Home, WAIT, wait_until};
use rusqlite::Connection;
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_models::image::codecs::jpeg::JpegEncoder;
use spotcast_models::image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage};
use spotcast_proto::{Body, StatusInfo};

/// Counts loads and embedded pictures. Installed only when `installed` is set.
struct Fake {
    installed: Arc<AtomicBool>,
    loads: Arc<AtomicUsize>,
    embeds: Arc<AtomicUsize>,
}

impl Fake {
    fn new(installed: bool) -> Self {
        Self {
            installed: Arc::new(AtomicBool::new(installed)),
            loads: Arc::new(AtomicUsize::new(0)),
            embeds: Arc::new(AtomicUsize::new(0)),
        }
    }
}

struct FakeModel {
    embeds: Arc<AtomicUsize>,
}

impl ImageModel for FakeModel {
    fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String> {
        self.embeds.fetch_add(inputs.len(), Ordering::SeqCst);
        Ok(inputs.iter().map(|i| vec![1.0, i[0] + 2.0, 0.5]).collect())
    }
}

impl ImageModelSource for Fake {
    fn installed(&self) -> bool {
        self.installed.load(Ordering::SeqCst)
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeModel {
            embeds: self.embeds.clone(),
        }))
    }
}

fn start(home: &Home, fake: &Fake) -> Engine {
    Engine::start_with_models(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(home.models()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(Fake {
            installed: fake.installed.clone(),
            loads: fake.loads.clone(),
            embeds: fake.embeds.clone(),
        }),
        spotcast_engine::apps::fixed_apps(Vec::new()),
    )
    .unwrap()
}

fn picture(width: u32, height: u32, shade: u8) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        Rgb([(x as u8).wrapping_add(shade), y as u8, shade])
    })
}

fn jpeg_bytes(img: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new(&mut out)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

/// A JPEG whose EXIF says it must be turned a quarter turn (orientation 6).
fn with_orientation_six(jpeg: &[u8]) -> Vec<u8> {
    let tiff = [
        b"II*\0".as_slice(),
        &8u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &0x0112u16.to_le_bytes(),
        &3u16.to_le_bytes(),
        &1u32.to_le_bytes(),
        &6u16.to_le_bytes(),
        &[0, 0],
        &0u32.to_le_bytes(),
    ]
    .concat();
    let payload = [b"Exif\0\0".as_slice(), &tiff].concat();
    let mut segment = vec![0xFF, 0xE1];
    segment.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    segment.extend_from_slice(&payload);
    [&jpeg[..2], &segment, &jpeg[2..]].concat()
}

/// Gives a file a modified time with a fraction of a second, so that a rename is a move.
fn stamp(path: &Path, seconds: u64) {
    let time = UNIX_EPOCH + Duration::new(1_700_000_000 + seconds, 123_456_789);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn db(home: &Home) -> Connection {
    Connection::open(home.data().join("spotcast.db")).unwrap()
}

fn count(home: &Home, sql: &str) -> i64 {
    db(home).query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Asks the engine to scan the folder now, and returns once it has done so.
fn rescan(client: &mut Client, docs: &Path) {
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
}

fn image_jobs_left(home: &Home) -> i64 {
    count(home, "SELECT count(*) FROM jobs WHERE kind = 'image'")
}

fn photos_indexed(status: &StatusInfo) -> u64 {
    status.photos.indexed
}

#[test]
fn photos_are_indexed_with_upright_thumbnails_and_status_says_so() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("photo.jpg"), jpeg_bytes(&picture(200, 150, 10))).unwrap();
    // Stored as the upright picture: 200 wide, turned, so 100 wide and 200 tall.
    let turned = jpeg_bytes(&picture(200, 100, 40));
    fs::write(docs.join("rotated.jpg"), with_orientation_six(&turned)).unwrap();
    fs::write(docs.join("broken.png"), b"this is not a picture").unwrap();
    picture(64, 64, 90).save(docs.join("icon.png")).unwrap();

    let fake = Fake::new(true);
    let engine = start(&home, &fake);
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    wait_until("the photos to be indexed", WAIT, || {
        let s = client.status();
        photos_indexed(&s) == 2 && s.photos.waiting == 0
    });

    let status = client.status();
    assert_eq!(status.photos.model, "ready");
    assert_eq!(status.failed, 1, "the broken picture failed");
    assert!(
        status
            .problems
            .iter()
            .any(|p| p.contains("could not be read"))
    );
    assert_eq!(
        fake.embeds.load(Ordering::SeqCst),
        2,
        "the icon needs no vector"
    );

    let conn = db(&home);
    let sizes: Vec<(String, i64, i64)> = conn
        .prepare("SELECT f.name, i.width, i.height FROM images i JOIN files f ON f.id = i.file_id ORDER BY f.name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(
        sizes,
        vec![
            ("icon.png".to_string(), 64, 64),
            ("photo.jpg".to_string(), 200, 150),
            ("rotated.jpg".to_string(), 100, 200),
        ]
    );
    let thumbnail = |name: &str| -> spotcast_models::image::DynamicImage {
        let jpeg: Vec<u8> = conn
            .query_row(
                "SELECT t.jpeg FROM thumbnails t JOIN files f ON f.id = t.file_id WHERE f.name = ?1",
                [name],
                |r| r.get(0),
            )
            .unwrap();
        spotcast_models::image::load_from_memory(&jpeg).unwrap()
    };
    let rotated = thumbnail("rotated.jpg");
    assert!(
        rotated.height() > rotated.width(),
        "the thumbnail is upright"
    );
    // Never enlarged: 200 pixels tall stays 200.
    assert_eq!(rotated.height(), 200);
    let landscape = thumbnail("photo.jpg");
    assert!(landscape.width() > landscape.height());
    drop(conn);
    engine.stop();
}

#[test]
fn touching_renaming_editing_and_deleting_photos_keeps_the_index_right() {
    let home = Home::new();
    let docs = home.docs();
    let photo = docs.join("photo.jpg");
    fs::write(&photo, jpeg_bytes(&picture(200, 150, 10))).unwrap();
    picture(200, 150, 70).save(docs.join("other.png")).unwrap();

    let fake = Fake::new(true);
    let engine = start(&home, &fake);
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    wait_until("both photos to be indexed", WAIT, || {
        photos_indexed(&client.status()) == 2
    });
    assert_eq!(fake.embeds.load(Ordering::SeqCst), 2);
    let vector_seq = |name: &str| -> i64 {
        db(&home)
            .query_row(
                "SELECT v.seq FROM image_vectors v JOIN files f ON f.id = v.file_id WHERE f.name = ?1",
                [name],
                |r| r.get(0),
            )
            .unwrap()
    };
    let first_seq = vector_seq("photo.jpg");

    // Touched, not changed: the scan queues a job, which finds the same hash.
    let later = SystemTime::now() + Duration::from_secs(86_400);
    File::options()
        .write(true)
        .open(&photo)
        .unwrap()
        .set_modified(later)
        .unwrap();
    rescan(&mut client, &docs);
    wait_until("the touched photo job to finish", WAIT, || {
        image_jobs_left(&home) == 0
    });
    assert_eq!(
        fake.embeds.load(Ordering::SeqCst),
        2,
        "a touched photo is not embedded again"
    );
    assert_eq!(vector_seq("photo.jpg"), first_seq);

    // Changed: a new vector with a higher seq replaces the old one.
    fs::write(&photo, jpeg_bytes(&picture(200, 150, 200))).unwrap();
    stamp(&photo, 500);
    rescan(&mut client, &docs);
    wait_until("the changed photo job to finish", WAIT, || {
        image_jobs_left(&home) == 0
    });
    assert_eq!(fake.embeds.load(Ordering::SeqCst), 3);
    assert!(vector_seq("photo.jpg") > first_seq);

    // Renamed: the same photo keeps its data, and nothing is embedded again.
    let renamed = docs.join("renamed.webp");
    fs::rename(&photo, &renamed).unwrap();
    rescan(&mut client, &docs);
    wait_until("the rename to settle", WAIT, || image_jobs_left(&home) == 0);
    assert_eq!(
        fake.embeds.load(Ordering::SeqCst),
        3,
        "a rename is not embedded again"
    );
    assert_eq!(count(&home, "SELECT count(*) FROM image_vectors"), 2);

    // Deleted: everything about the photo goes with it.
    fs::remove_file(&renamed).unwrap();
    rescan(&mut client, &docs);
    wait_until("the photo to be gone", WAIT, || {
        photos_indexed(&client.status()) == 1
    });
    assert_eq!(count(&home, "SELECT count(*) FROM thumbnails"), 1);
    assert_eq!(count(&home, "SELECT count(*) FROM images"), 1);
    engine.stop();
}

#[test]
fn without_a_model_photos_wait_and_check_models_starts_them() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("photo.jpg"), jpeg_bytes(&picture(200, 150, 10))).unwrap();

    let fake = Fake::new(false);
    let engine = start(&home, &fake);
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    wait_until("the photo to be queued", WAIT, || {
        client.status().photos.waiting == 1
    });
    let status = client.status();
    assert_eq!(status.photos.model, "missing");
    assert_eq!(status.waiting, 0, "blocked jobs are not work that is left");
    assert_eq!(fake.loads.load(Ordering::SeqCst), 0);

    fake.installed.store(true, Ordering::SeqCst);
    client.ok(Body::CheckModels);
    wait_until("the photo to be indexed", WAIT, || {
        photos_indexed(&client.status()) == 1
    });
    assert_eq!(client.status().photos.model, "ready");
    engine.stop();
}
