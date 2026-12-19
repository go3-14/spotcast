//! Finding photos like one photo, through the socket, in process, with fake models.
//!
//! As in `photo_search.rs`, a photo of shade S has the vector at angle `(S / 255 - 0.5) * 2`
//! radians, so photos with close shades are close to each other.
#![cfg(unix)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Client, Home, WAIT, wait_until};
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, TextModel, TextModelSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_models::image::{Rgb, RgbImage};
use spotcast_proto::{Body, ReplyBody, ResultItem, error_code};

struct FakeImages;

struct FakeImageModel;

impl ImageModel for FakeImageModel {
    fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String> {
        // The first number is the top-left pixel, scaled to -1..1.
        Ok(inputs
            .iter()
            .map(|i| vec![i[0].cos(), i[0].sin()])
            .collect())
    }
}

impl ImageModelSource for FakeImages {
    fn installed(&self) -> bool {
        true
    }
    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        Ok(Box::new(FakeImageModel))
    }
}

/// No text model: similar photos never need one.
struct NoText;

struct NeverText;

impl TextModel for NeverText {
    fn embed(&mut self, _text: &str) -> Result<Vec<f32>, String> {
        Err("no text model in this test".into())
    }
}

impl TextModelSource for NoText {
    fn installed(&self) -> bool {
        false
    }
    fn load(&self) -> Result<Box<dyn TextModel>, String> {
        Ok(Box::new(NeverText))
    }
}

fn start(home: &Home) -> Engine {
    let query_model = QueryModel::new(Arc::new(NoText), Duration::from_secs(600));
    Engine::start_with_sources(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(home.models()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(FakeImages),
        Arc::new(query_model),
        spotcast_engine::apps::fixed_apps(Vec::new()),
    )
    .unwrap()
}

fn solid(shade: u8) -> RgbImage {
    RgbImage::from_pixel(200, 150, Rgb([shade, shade, shade]))
}

/// Writes `photo<shade>.png` for each shade and waits until all have vectors.
fn add_photos(client: &mut Client, home: &Home, shades: &[u8]) {
    let docs = home.docs();
    for shade in shades {
        solid(*shade)
            .save(docs.join(format!("photo{shade:03}.png")))
            .unwrap();
    }
    client.add_folder(&docs);
    wait_until("the photos to be indexed", WAIT, || {
        let status = client.status();
        status.photos.indexed == shades.len() as u64 && status.photos.waiting == 0
    });
}

fn similar(client: &mut Client, path: &std::path::Path, limit: u32) -> Vec<ResultItem> {
    let reply = client
        .request(Body::Similar {
            path: path.to_str().unwrap().to_string(),
            limit,
        })
        .pop()
        .unwrap();
    match reply.body {
        ReplyBody::Results {
            complete: true,
            items,
            photos,
            ..
        } => {
            assert!(items.is_empty());
            photos
        }
        other => panic!("not a complete result: {other:?}"),
    }
}

fn names(photos: &[ResultItem]) -> Vec<&str> {
    photos.iter().map(|p| p.name.as_str()).collect()
}

fn error_of(client: &mut Client, body: Body) -> (String, String) {
    match client.request(body).pop().unwrap().body {
        ReplyBody::Error { code, message } => (code, message),
        other => panic!("not an error: {other:?}"),
    }
}

#[test]
fn similar_photos_come_through_the_socket_and_follow_a_replacement() {
    let home = Home::new();
    let engine = start(&home);
    let mut client = Client::connect(&home.socket());
    add_photos(&mut client, &home, &[255, 200, 170, 0]);
    let start_photo = home.docs().join("photo255.png");

    // Closest first. The photo itself is never in the list, and neither is one that looks
    // very different (shade 0).
    let photos = similar(&mut client, &start_photo, 50);
    assert_eq!(names(&photos), ["photo200.png", "photo170.png"]);
    assert!(
        photos
            .iter()
            .all(|p| p.reason == spotcast_proto::Reason::LooksLike)
    );
    assert!(photos[0].score.unwrap() > photos[1].score.unwrap());
    // The limit is respected.
    assert_eq!(similar(&mut client, &start_photo, 1).len(), 1);

    // Replace the last photo with a copy of the start photo. Its new vector must count,
    // so it comes first, and the old one must not.
    solid(255).save(home.docs().join("photo000.png")).unwrap();
    wait_until("the replaced photo to be indexed", WAIT, || {
        similar(&mut client, &start_photo, 50)
            .first()
            .is_some_and(|p| p.name == "photo000.png")
    });
    let photos = similar(&mut client, &start_photo, 50);
    assert_eq!(names(&photos)[0], "photo000.png");
    assert!(photos[0].score.unwrap() > 0.99);
    engine.stop();
}

#[test]
fn similar_refuses_bad_requests_with_plain_sentences() {
    let home = Home::new();
    let engine = start(&home);
    let mut client = Client::connect(&home.socket());
    add_photos(&mut client, &home, &[255, 200]);
    let photo = home.docs().join("photo255.png");

    let (code, message) = error_of(
        &mut client,
        Body::Similar {
            path: home.dir.path().join("elsewhere.png").display().to_string(),
            limit: 5,
        },
    );
    assert_eq!(code, error_code::NOT_FOUND);
    assert!(message.contains("searched"), "{message}");

    let (code, _) = error_of(
        &mut client,
        Body::Similar {
            path: "photo255.png".into(),
            limit: 5,
        },
    );
    assert_eq!(code, error_code::INVALID);

    for limit in [0, 201] {
        let (code, message) = error_of(
            &mut client,
            Body::Similar {
                path: photo.display().to_string(),
                limit,
            },
        );
        assert_eq!(code, error_code::INVALID);
        assert_eq!(message, "the limit must be from 1 to 200");
    }
    // The connection still works after the errors.
    assert_eq!(similar(&mut client, &photo, 5).len(), 1);
    engine.stop();
}
