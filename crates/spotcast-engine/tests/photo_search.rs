//! Searching photos through the socket, in process, with fake models.
//!
//! Picture shades stand for directions: a photo of shade S has the vector at angle
//! `(S / 255 - 0.5) * 2` radians, and a description is the angle of the shade it means.
#![cfg(unix)]

mod common;

use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use common::{Client, Home, WAIT, wait_until};
use rusqlite::Connection;
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, TextModel, TextModelSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_models::image::{Rgb, RgbImage};
use spotcast_proto::{Body, Reply, ReplyBody, ResultItem};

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

/// Words that mean a shade. Anything else points the other way, so nothing matches.
fn angle_of(text: &str) -> f32 {
    match text {
        "bright" => 1.0,
        "dark" => -1.0,
        "middle" => 0.0,
        _ => 3.0,
    }
}

#[derive(Default)]
struct TextControl {
    installed: AtomicBool,
    fail: AtomicBool,
    closed: Mutex<bool>,
    changed: Condvar,
    loads: AtomicUsize,
}

impl TextControl {
    fn new() -> Arc<Self> {
        let control = Arc::new(Self::default());
        control.installed.store(true, Ordering::SeqCst);
        control
    }

    fn hold_loads(&self, closed: bool) {
        *self.closed.lock().unwrap() = closed;
        self.changed.notify_all();
    }
}

struct FakeText(Arc<TextControl>);

struct FakeTextModel;

impl TextModel for FakeTextModel {
    fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let a = angle_of(text.trim());
        Ok(vec![a.cos(), a.sin()])
    }
}

impl TextModelSource for FakeText {
    fn installed(&self) -> bool {
        self.0.installed.load(Ordering::SeqCst)
    }
    fn load(&self) -> Result<Box<dyn TextModel>, String> {
        let mut closed = self.0.closed.lock().unwrap();
        while *closed {
            closed = self.0.changed.wait(closed).unwrap();
        }
        self.0.loads.fetch_add(1, Ordering::SeqCst);
        if self.0.fail.load(Ordering::SeqCst) {
            return Err("the fake model fails".into());
        }
        Ok(Box::new(FakeTextModel))
    }
}

fn start(home: &Home, text: &Arc<TextControl>) -> Engine {
    start_in(home, text, None)
}

fn start_in(home: &Home, text: &Arc<TextControl>, home_dir: Option<std::path::PathBuf>) -> Engine {
    let query_model = QueryModel::new(Arc::new(FakeText(text.clone())), Duration::from_secs(600));
    Engine::start_with_sources(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(home.models()),
            home_dir,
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

/// Writes photos named `<prefix><shade>.png` and returns once they all have vectors.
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

fn search(client: &mut Client, query: &str, photos: bool) -> Vec<Reply> {
    client.request(Body::Search {
        query: query.to_string(),
        limit: 50,
        photos,
        apps: false,
    })
}

fn final_photos(replies: &[Reply]) -> Vec<String> {
    match &replies.last().unwrap().body {
        ReplyBody::Results {
            complete: true,
            photos,
            ..
        } => photos.iter().map(|p| p.name.clone()).collect(),
        other => panic!("not a complete result: {other:?}"),
    }
}

fn completes(replies: &[Reply]) -> Vec<bool> {
    replies
        .iter()
        .map(|r| matches!(r.body, ReplyBody::Results { complete: true, .. }))
        .collect()
}

#[test]
fn a_description_finds_photos_after_names_and_contents() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    fs::write(home.docs().join("bright.txt"), "a bright idea").unwrap();
    add_photos(&mut client, &home, &[255, 200, 128, 0]);
    wait_until("the text file to be searchable", WAIT, || {
        client
            .search_names("bright")
            .contains(&"bright.txt".to_string())
    });

    let replies = search(&mut client, "bright", true);
    // Names, names with contents, then everything.
    assert_eq!(completes(&replies), [false, false, true], "{replies:?}");
    // 255, 200 and 128 are within a quarter turn of the query. Shade 0 points away.
    assert_eq!(
        final_photos(&replies),
        ["photo255.png", "photo200.png", "photo128.png"]
    );
    let ReplyBody::Results { photos, items, .. } = &replies.last().unwrap().body else {
        unreachable!()
    };
    assert_eq!(items[0].name, "bright.txt");
    assert!(photos[0].score.unwrap() > photos[1].score.unwrap());
    assert!(
        photos
            .iter()
            .all(|p| p.reason == spotcast_proto::Reason::LooksLike)
    );
    // The first two replies carry no photos.
    for reply in &replies[..2] {
        let ReplyBody::Results { photos, .. } = &reply.body else {
            panic!()
        };
        assert!(photos.is_empty());
    }

    // Other directions.
    assert_eq!(
        final_photos(&search(&mut client, "dark", true))[0],
        "photo000.png"
    );
    // Nothing matches: no photos, and one reply fewer, because none follow.
    let replies = search(&mut client, "gibberish", true);
    assert!(final_photos(&replies).is_empty());
    engine.stop();
}

#[test]
fn text_that_is_not_a_description_and_the_off_switch_skip_photos() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    add_photos(&mut client, &home, &[255]);
    for (query, photos) in [("bright.png", true), ("br", true), ("bright", false)] {
        let replies = search(&mut client, query, photos);
        assert_eq!(completes(&replies), [false, true], "{query}");
        assert!(final_photos(&replies).is_empty(), "{query}");
    }
    assert_eq!(
        text.loads.load(Ordering::SeqCst),
        0,
        "the model was not needed"
    );
    // A search with photos on does load it.
    assert_eq!(final_photos(&search(&mut client, "bright", true)).len(), 1);
    assert_eq!(text.loads.load(Ordering::SeqCst), 1);
    engine.stop();
}

#[test]
fn without_the_text_model_the_second_reply_is_already_complete() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    add_photos(&mut client, &home, &[255]);
    text.installed.store(false, Ordering::SeqCst);
    let replies = search(&mut client, "bright", true);
    assert_eq!(completes(&replies), [false, true]);
    assert!(final_photos(&replies).is_empty());
    let status = client.status();
    assert!(
        status
            .problems
            .iter()
            .any(|p| p.contains("text model is not downloaded")),
        "{:?}",
        status.problems
    );
    engine.stop();
}

#[test]
fn a_failing_model_gives_no_photos_and_status_says_why() {
    let home = Home::new();
    let text = TextControl::new();
    text.fail.store(true, Ordering::SeqCst);
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    add_photos(&mut client, &home, &[255]);
    let replies = search(&mut client, "bright", true);
    assert_eq!(completes(&replies), [false, false, true]);
    assert!(final_photos(&replies).is_empty());
    let status = client.status();
    assert!(
        status
            .problems
            .iter()
            .any(|p| p.contains("Photo search is not working")),
        "{:?}",
        status.problems
    );
    engine.stop();
}

#[test]
fn names_and_contents_do_not_wait_for_the_model_to_load() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    fs::write(home.docs().join("bright.txt"), "a bright idea").unwrap();
    add_photos(&mut client, &home, &[255]);
    wait_until("the text file to be searchable", WAIT, || {
        client
            .search_names("bright")
            .contains(&"bright.txt".to_string())
    });
    text.hold_loads(true);
    let id = client.send(Body::Search {
        query: "bright".into(),
        limit: 50,
        photos: true,
        apps: false,
    });
    // Both early replies arrive while the model is still loading.
    for _ in 0..2 {
        let reply = client.read();
        assert_eq!(reply.id, id);
        assert!(matches!(
            reply.body,
            ReplyBody::Results {
                complete: false,
                ..
            }
        ));
    }
    text.hold_loads(false);
    let last = client.read();
    let ReplyBody::Results {
        complete: true,
        photos,
        ..
    } = last.body
    else {
        panic!("{last:?}")
    };
    assert_eq!(photos.len(), 1);

    engine.stop();
}

#[test]
fn a_newer_search_ends_one_that_waits_for_the_model() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    add_photos(&mut client, &home, &[255]);
    text.hold_loads(true);
    let first = client.send(Body::Search {
        query: "bright".into(),
        limit: 50,
        photos: true,
        apps: false,
    });
    // Wait for its early replies, then replace it with a search that needs no model.
    for _ in 0..2 {
        assert_eq!(client.read().id, first);
    }
    let second = client.send(Body::Search {
        query: "bright".into(),
        limit: 50,
        photos: false,
        apps: false,
    });
    let mut seen = Vec::new();
    while seen.len() < 3 {
        let reply = client.read();
        seen.push((reply.id, reply.body));
    }
    assert!(
        seen.iter()
            .any(|(id, b)| *id == first && matches!(b, ReplyBody::Cancelled))
    );
    assert!(
        seen.iter()
            .any(|(id, b)| *id == second && matches!(b, ReplyBody::Results { complete: true, .. }))
    );
    text.hold_loads(false);
    engine.stop();
}

#[test]
fn warm_up_loads_the_model_and_replies_at_once() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    text.hold_loads(true);
    // The reply comes while the load is still held.
    client.ok(Body::WarmUp);
    assert_eq!(text.loads.load(Ordering::SeqCst), 0);
    text.hold_loads(false);
    wait_until("the model to load", WAIT, || {
        text.loads.load(Ordering::SeqCst) == 1
    });
    engine.stop();
}

/// Photo states for the test below. Set after the change is committed.
const NORMAL: u8 = 0;
const DELETED: u8 = 1;
const REPLACED: u8 = 2;
const RENAMED: u8 = 3;

#[test]
fn deleted_replaced_and_renamed_photos_are_never_shown_afterwards() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    let shades: Vec<u8> = (232..=255).collect();
    add_photos(&mut client, &home, &shades);
    let conn = Connection::open(home.data().join("spotcast.db")).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn.busy_timeout(Duration::from_secs(10)).unwrap();
    let ids: Vec<(String, i64)> = conn
        .prepare("SELECT name, id FROM files WHERE kind = 'image' ORDER BY name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(ids.len(), 24);
    let by_id: std::collections::HashMap<i64, usize> = ids
        .iter()
        .enumerate()
        .map(|(i, (_, id))| (*id, i))
        .collect();
    let states: Arc<Vec<AtomicU8>> = Arc::new((0..24).map(|_| AtomicU8::new(NORMAL)).collect());
    let finished = Arc::new(AtomicBool::new(false));
    let socket = home.socket();

    let searchers: Vec<_> = (0..4)
        .map(|_| {
            let (states, finished, socket) = (states.clone(), finished.clone(), socket.clone());
            let by_id = by_id.clone();
            std::thread::spawn(move || {
                let mut client = Client::connect(&socket);
                let mut searches = 0;
                let mut after_end = 0;
                while after_end < 5 {
                    if finished.load(Ordering::SeqCst) {
                        after_end += 1;
                    }
                    // What was committed before this search started.
                    let before: Vec<u8> = states.iter().map(|s| s.load(Ordering::SeqCst)).collect();
                    let replies = client.request(Body::Search {
                        query: "bright".into(),
                        limit: 50,
                        photos: true,
                        apps: false,
                    });
                    let ReplyBody::Results {
                        complete: true,
                        photos,
                        ..
                    } = &replies.last().unwrap().body
                    else {
                        panic!("{replies:?}");
                    };
                    for photo in photos {
                        check(photo, &before, &by_id);
                    }
                    searches += 1;
                }
                searches
            })
        })
        .collect();

    let set = |i: usize, state: u8| states[i].store(state, Ordering::SeqCst);
    let far = [(-126i8) as u8, 18u8];
    for step in 0..8usize {
        let delete = step;
        let replace = 8 + step;
        let rename = 16 + step;
        conn.execute("DELETE FROM files WHERE id = ?1", [ids[delete].1])
            .unwrap();
        set(delete, DELETED);
        // A new vector with a new seq that points away from "bright".
        conn.execute(
            "DELETE FROM image_vectors WHERE file_id = ?1",
            [ids[replace].1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO image_vectors (file_id, model, scale, vector) VALUES (?1, ?2, ?3, ?4)",
            (
                ids[replace].1,
                spotcast_engine::photos::MODEL_KEY,
                1.0f32 / 127.0,
                far.to_vec(),
            ),
        )
        .unwrap();
        set(replace, REPLACED);
        conn.execute(
            "UPDATE files SET name = ?1 WHERE id = ?2",
            (format!("renamed{step}.png"), ids[rename].1),
        )
        .unwrap();
        set(rename, RENAMED);
        std::thread::sleep(Duration::from_millis(15));
    }
    finished.store(true, Ordering::SeqCst);
    let total: usize = searchers.into_iter().map(|s| s.join().unwrap()).sum();
    assert!(total >= 20, "only {total} searches ran");

    // At the end only the 8 renamed photos are left in the results.
    let replies = search(&mut client, "bright", true);
    let names = final_photos(&replies);
    assert_eq!(names.len(), 8, "{names:?}");
    assert!(names.iter().all(|n| n.starts_with("renamed")), "{names:?}");
    engine.stop();
}

fn check(photo: &ResultItem, before: &[u8], by_id: &std::collections::HashMap<i64, usize>) {
    let index = by_id[&photo.id];
    match before[index] {
        DELETED => panic!("a deleted photo was shown: {}", photo.name),
        REPLACED => panic!(
            "a replaced photo was shown for its old vector: {}",
            photo.name
        ),
        RENAMED => assert!(
            photo.name.starts_with("renamed"),
            "a renamed photo was shown by its old name: {}",
            photo.name
        ),
        _ => {}
    }
}

#[test]
fn filters_narrow_names_contents_and_photos() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start(&home, &text);
    let mut client = Client::connect(&home.socket());
    fs::write(home.docs().join("bright.txt"), "a bright idea").unwrap();
    fs::write(home.docs().join("bright.md"), "bright notes").unwrap();
    add_photos(&mut client, &home, &[255, 200, 128, 0]);
    wait_until("the text files to be searchable", WAIT, || {
        client.search_names("bright").len() == 2
    });

    // Only the Markdown file passes, and no picture can pass, so no photos are looked for.
    let replies = search(&mut client, "bright type:md", true);
    assert_eq!(completes(&replies), [false, true], "{replies:?}");
    assert_eq!(client.search_names("bright type:md"), ["bright.md"]);
    assert!(final_photos(&replies).is_empty());
    assert_eq!(client.search_names("bright type:txt"), ["bright.txt"]);

    // An invalid filter is plain text: no file has the word "type:banana".
    assert!(client.search_names("bright type:banana").is_empty());

    // Filters alone: one complete reply, with the reason "filter" and no photos.
    let replies = search(&mut client, "type:md", true);
    assert_eq!(completes(&replies), [true], "{replies:?}");
    let ReplyBody::Results { items, photos, .. } = &replies[0].body else {
        panic!("{replies:?}")
    };
    assert_eq!(
        items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        ["bright.md"]
    );
    assert_eq!(items[0].reason, spotcast_proto::Reason::Filter);
    assert!(photos.is_empty());

    // A picture filter with a description finds photos and no text files.
    let replies = search(&mut client, "bright is:image", true);
    assert_eq!(
        final_photos(&replies),
        ["photo255.png", "photo200.png", "photo128.png"]
    );
    assert!(client.search_names("bright is:image").is_empty());
    engine.stop();
}

#[test]
fn in_and_home_filters_choose_by_place() {
    let home = Home::new();
    let text = TextControl::new();
    let engine = start_in(&home, &text, Some(home.dir.path().to_path_buf()));
    let mut client = Client::connect(&home.socket());
    let other = home.dir.path().join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(home.docs().join("bright.txt"), "bright").unwrap();
    fs::write(other.join("bright.txt"), "bright").unwrap();
    client.add_folder(&home.docs());
    client.add_folder(&other);
    wait_until("both files to be searchable", WAIT, || {
        client.search_names("bright").len() == 2
    });

    assert_eq!(client.search_names("bright in:docs").len(), 1);
    let in_docs = client.search_names("in:~/docs");
    assert_eq!(in_docs, ["bright.txt"]);
    let absolute = format!("bright in:\"{}\"", other.display());
    let found = client.search(&absolute);
    assert_eq!(found.len(), 1);
    assert!(found[0].path.starts_with(other.to_str().unwrap()));
    assert!(client.search_names("bright in:nowhere").is_empty());
    engine.stop();
}
