//! Text read from pictures, from start to finish, in process, with a fake reader.
#![cfg(unix)]

mod common;

use std::fs::{self, File};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use common::{Client, Home, WAIT, wait_until};
use rusqlite::Connection;
use spotcast_core::Result as CoreResult;
use spotcast_core::passages::TokenCounter;
use spotcast_core::text::TextHandler;
use spotcast_core::watch::system_backend;
use spotcast_engine::image_text::{TextReader, TextReaderSource};
use spotcast_engine::passage_embed::{PassageModel, PassageModelSource};
use spotcast_engine::pdf::Child;
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, TextModel, TextModelSource};
use spotcast_engine::{Config, Engine, ShutdownHandle, Sources};
use spotcast_models::image::{Rgb, RgbImage};
use spotcast_proto::{Body, PreviewContent, Reason, ReplyBody};

/// The reader looks at the first pixel's red value, which is the shade the picture was
/// made with. Shades choose what it finds.
const TEXT_ONE: u8 = 1; // "Quarterly report"
const TEXT_TWO: u8 = 2; // "Invoice total"
const NO_TEXT: u8 = 3;
const FAILS: u8 = 4;
const PANICS: u8 = 5;

struct FakeReader {
    reads: Arc<AtomicUsize>,
    gate: Arc<AtomicBool>,
}

impl TextReader for FakeReader {
    fn read(&mut self, img: &RgbImage) -> Result<String, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        while self.gate.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        match img.get_pixel(0, 0)[0] {
            TEXT_ONE => Ok("Quarterly report\n\nTotal 42".to_string()),
            TEXT_TWO => Ok("Invoice total".to_string()),
            NO_TEXT => Ok("   \n ".to_string()),
            FAILS => Err("the reader could not make sense of it".to_string()),
            PANICS => panic!("a reader bug"),
            _ => Ok(String::new()),
        }
    }
}

/// A reader that can be installed or not, and that counts its loads and reads.
#[derive(Clone)]
struct FakeSource {
    key: &'static str,
    installed: Arc<AtomicBool>,
    loads: Arc<AtomicUsize>,
    reads: Arc<AtomicUsize>,
    gate: Arc<AtomicBool>,
}

impl FakeSource {
    fn new(key: &'static str) -> Self {
        Self {
            key,
            installed: Arc::new(AtomicBool::new(true)),
            loads: Arc::default(),
            reads: Arc::default(),
            gate: Arc::default(),
        }
    }
}

impl TextReaderSource for FakeSource {
    fn key(&self) -> &str {
        self.key
    }

    fn installed(&self) -> bool {
        self.installed.load(Ordering::SeqCst)
    }

    fn load(&self) -> Result<Box<dyn TextReader>, String> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeReader {
            reads: self.reads.clone(),
            gate: self.gate.clone(),
        }))
    }
}

/// Passages about "quarterly" point one way, all other text the other way. The query
/// "financial ..." points the first way, so a meaning search finds only the quarterly text.
struct Words;

impl TokenCounter for Words {
    fn token_spans(&self, text: &str) -> CoreResult<Vec<Range<usize>>> {
        let mut out = Vec::new();
        let mut start = None;
        for (i, c) in text.char_indices() {
            match (c.is_whitespace(), start) {
                (true, Some(s)) => {
                    out.push(s..i);
                    start = None;
                }
                (false, None) => start = Some(i),
                _ => {}
            }
        }
        if let Some(s) = start {
            out.push(s..text.len());
        }
        Ok(out)
    }

    fn overhead(&self) -> usize {
        2
    }
}

struct FakePassageModel;

impl PassageModel for FakePassageModel {
    fn counter(&self) -> &dyn TokenCounter {
        &Words
    }

    fn exact_tokens(&self, text: &str) -> Result<usize, String> {
        Ok(text.split_whitespace().count())
    }

    fn prefix_tokens(&self) -> usize {
        0
    }

    fn embed(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        Ok(passages
            .iter()
            .map(|p| {
                if p.to_lowercase().contains("quarterly") {
                    vec![1.0, 0.0, 0.0]
                } else {
                    vec![0.0, 1.0, 0.0]
                }
            })
            .collect())
    }
}

struct FakePassages {
    installed: Arc<AtomicBool>,
}

impl PassageModelSource for FakePassages {
    fn key(&self) -> &str {
        "fake-text/v1"
    }

    fn installed(&self) -> bool {
        self.installed.load(Ordering::SeqCst)
    }

    fn load(&self) -> Result<Box<dyn PassageModel>, String> {
        Ok(Box::new(FakePassageModel))
    }
}

struct FakeQueryModel;

impl TextModel for FakeQueryModel {
    fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
        // Only the query about money points at the quarterly passages.
        Ok(if text.contains("financial") {
            vec![1.0, 0.0, 0.0]
        } else {
            vec![0.0, 0.0, 1.0]
        })
    }
}

struct FakeQuery;

impl TextModelSource for FakeQuery {
    fn installed(&self) -> bool {
        true
    }

    fn load(&self) -> Result<Box<dyn TextModel>, String> {
        Ok(Box::new(FakeQueryModel))
    }
}

/// No photo model, so that only the picture text is involved.
struct NoPhotos;

impl ImageModelSource for NoPhotos {
    fn installed(&self) -> bool {
        false
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        Err("no photo model in this test".to_string())
    }
}

fn start(home: &Home, reader: &FakeSource, passages: &Arc<AtomicBool>) -> Engine {
    let text = Arc::new(spotcast_engine::query_model::SiglipTextSource::new(Some(
        home.models(),
    )));
    let query_model = Arc::new(QueryModel::new(text, Duration::from_secs(600)));
    Engine::start_with(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(home.models()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(system_backend),
        Sources {
            photo_models: Arc::new(NoPhotos),
            query_model,
            apps: spotcast_engine::apps::fixed_apps(Vec::new()),
            text: Box::new(|db| Arc::new(TextHandler::new(db))),
            pdf_child: Child::current(),
            passage_models: Arc::new(FakePassages {
                installed: passages.clone(),
            }),
            meaning_model: Arc::new(QueryModel::new(
                Arc::new(FakeQuery),
                Duration::from_secs(600),
            )),
            text_reader: Arc::new(reader.clone()),
        },
    )
    .unwrap()
}

fn passages_on() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(true))
}

fn picture(shade: u8) -> RgbImage {
    RgbImage::from_fn(200, 150, |x, y| {
        Rgb([(x as u8).wrapping_add(shade), y as u8, shade])
    })
}

fn save_picture(path: &Path, shade: u8) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    picture(shade).save(path).unwrap();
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

/// Passage vectors of the pictures only.
fn picture_vectors(home: &Home) -> i64 {
    count(
        home,
        "SELECT count(*) FROM passage_vectors v JOIN passages p ON p.id = v.passage_id \
         JOIN sections s ON s.id = p.section_id JOIN files f ON f.id = s.file_id \
         WHERE f.kind = 'image'",
    )
}

fn count(home: &Home, sql: &str) -> i64 {
    db(home).query_row(sql, [], |r| r.get(0)).unwrap()
}

fn set_folder(client: &mut Client, docs: &Path, on: bool) -> bool {
    match client.ok(Body::SetFolder {
        path: docs.display().to_string(),
        read_images: on,
    }) {
        ReplyBody::Folder { folder } => folder.read_images,
        other => panic!("{other:?}"),
    }
}

/// Waits until the picture jobs and the picture rows are settled, and no read is running.
fn wait_settled(client: &mut Client) {
    wait_until("the picture text to be read", WAIT, || {
        let s = client.status();
        s.image_text.waiting == 0 && s.running == 0 && s.waiting + s.retrying == 0
    });
}

/// The name, kind and reason of each result, sorted by name, since the order of
/// results is not what these tests are about.
fn texts_found(client: &mut Client, query: &str) -> Vec<(String, String, Reason)> {
    let mut found: Vec<_> = client
        .search(query)
        .into_iter()
        .map(|item| (item.name, item.kind, item.reason))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

#[test]
fn text_in_pictures_is_off_by_default_and_on_and_off_per_folder() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(&docs.join("pic.png"), TEXT_ONE);
    fs::write(docs.join("plain.txt"), "quarterly notes").unwrap();

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    let status = client.status();
    assert_eq!(status.image_text.folders, 0);
    assert_eq!(status.image_text.waiting, 0);
    assert_eq!(
        count(&home, "SELECT count(*) FROM jobs WHERE kind = 'image_text'"),
        0
    );
    assert_eq!(reader.reads.load(Ordering::SeqCst), 0);
    assert_eq!(
        texts_found(&mut client, "quarterly"),
        vec![("plain.txt".into(), "text".into(), Reason::Contents)]
    );

    assert!(set_folder(&mut client, &docs, true));
    wait_settled(&mut client);
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
    assert_eq!(client.status().image_text.folders, 1);
    assert_eq!(
        texts_found(&mut client, "quarterly"),
        vec![
            ("pic.png".into(), "image".into(), Reason::Contents),
            ("plain.txt".into(), "text".into(), Reason::Contents),
        ]
    );
    // The filter and the preview work for a picture found by its text.
    let filtered = client.search("is:image quarterly");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].name, "pic.png");
    let file_id = filtered[0].id;
    let preview = client.ok(Body::Preview {
        file_id,
        path: docs.join("pic.png").display().to_string(),
        line: None,
        page: None,
        max_px: None,
    });
    let ReplyBody::Preview { preview } = preview else {
        panic!("not a preview: {preview:?}");
    };
    assert!(matches!(preview.content, PreviewContent::Image { .. }));

    assert!(!set_folder(&mut client, &docs, false));
    assert_eq!(client.status().image_text.folders, 0);
    assert!(
        texts_found(&mut client, "quarterly")
            .iter()
            .all(|r| r.0 != "pic.png")
    );
    assert_eq!(
        count(
            &home,
            "SELECT count(*) FROM sections s JOIN files f ON f.id = s.file_id WHERE f.kind = 'image'"
        ),
        0
    );
    assert_eq!(count(&home, "SELECT count(*) FROM image_text"), 0);
    assert_eq!(
        count(
            &home,
            "SELECT count(*) FROM jobs WHERE kind IN ('image_text', 'embed') AND file_id IN (SELECT id FROM files WHERE kind = 'image')"
        ),
        0
    );
    engine.stop();
}

#[test]
fn meaning_search_finds_a_picture_by_its_text_and_forgets_it_when_switched_off() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(&docs.join("pic.png"), TEXT_ONE);
    fs::write(docs.join("other.txt"), "garden hose").unwrap();

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    set_folder(&mut client, &docs, true);
    wait_until("the picture's passages", WAIT, || {
        picture_vectors(&home) == 1
    });
    // No word of the query is in the picture, so only meaning can find it.
    let found = client.search("financial summary");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "pic.png");
    assert_eq!(found[0].reason, Reason::Meaning);

    set_folder(&mut client, &docs, false);
    assert_eq!(picture_vectors(&home), 0);
    assert!(client.search("financial summary").is_empty());
    engine.stop();
}

#[test]
fn a_touched_picture_is_not_read_again_and_keeps_its_text() {
    let home = Home::new();
    let docs = home.docs();
    let pic = docs.join("pic.png");
    save_picture(&pic, TEXT_ONE);
    stamp(&pic, 1);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);

    stamp(&pic, 2);
    wait_until("the touch to be seen", WAIT, || {
        client.status().image_text.waiting == 0
            && count(&home, "SELECT count(*) FROM jobs WHERE kind = 'image_text'") == 0
    });
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    wait_settled(&mut client);
    assert_eq!(
        reader.reads.load(Ordering::SeqCst),
        1,
        "same contents, not read again"
    );
    assert_eq!(texts_found(&mut client, "quarterly").len(), 1);

    // Renamed: the text moves with it, and it is not read again.
    fs::rename(&pic, docs.join("renamed.png")).unwrap();
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    wait_settled(&mut client);
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        texts_found(&mut client, "quarterly"),
        vec![("renamed.png".into(), "image".into(), Reason::Contents)]
    );
    engine.stop();
}

#[test]
fn an_edited_picture_loses_old_text_and_an_edit_with_no_text_removes_it() {
    let home = Home::new();
    let docs = home.docs();
    let pic = docs.join("pic.png");
    save_picture(&pic, TEXT_ONE);
    stamp(&pic, 1);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);

    save_picture(&pic, TEXT_TWO);
    stamp(&pic, 2);
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    wait_settled(&mut client);
    assert!(texts_found(&mut client, "quarterly").is_empty());
    assert_eq!(texts_found(&mut client, "invoice").len(), 1);

    save_picture(&pic, NO_TEXT);
    stamp(&pic, 3);
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    wait_settled(&mut client);
    assert!(texts_found(&mut client, "invoice").is_empty());
    assert_eq!(
        count(&home, "SELECT count(*) FROM image_text"),
        1,
        "read, no text"
    );
    engine.stop();
}

#[test]
fn a_result_that_comes_after_switching_off_is_dropped() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(&docs.join("pic.png"), TEXT_ONE);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    reader.gate.store(true, Ordering::SeqCst);
    set_folder(&mut client, &docs, true);
    wait_until("the reader to start", WAIT, || {
        reader.reads.load(Ordering::SeqCst) == 1
    });

    set_folder(&mut client, &docs, false);
    reader.gate.store(false, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(client.status().running, 0);
    assert_eq!(count(&home, "SELECT count(*) FROM sections"), 0);
    assert_eq!(count(&home, "SELECT count(*) FROM image_text"), 0);
    assert_eq!(
        count(&home, "SELECT count(*) FROM jobs WHERE kind = 'image_text'"),
        0
    );
    engine.stop();
}

#[test]
fn an_undecodable_picture_has_no_text_and_no_failed_text_job() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("broken.png"), vec![7u8; 300]).unwrap();
    save_picture(&docs.join("good.png"), TEXT_ONE);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    assert_eq!(count(&home, "SELECT count(*) FROM image_text"), 2);
    assert_eq!(
        count(
            &home,
            "SELECT count(*) FROM jobs WHERE kind = 'image_text' AND state = 'failed'"
        ),
        0
    );
    assert_eq!(
        texts_found(&mut client, "quarterly").len(),
        1,
        "the other picture is still read"
    );
    engine.stop();
}

#[test]
fn a_reader_error_fails_the_picture_removes_its_old_text_and_leaves_the_others() {
    let home = Home::new();
    let docs = home.docs();
    let bad = docs.join("bad.png");
    save_picture(&bad, TEXT_ONE);
    save_picture(&docs.join("good.png"), TEXT_TWO);
    stamp(&bad, 1);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    assert_eq!(texts_found(&mut client, "quarterly").len(), 1);

    save_picture(&bad, FAILS);
    stamp(&bad, 2);
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    wait_settled(&mut client);
    assert!(
        texts_found(&mut client, "quarterly").is_empty(),
        "the old text no longer fits"
    );
    assert_eq!(texts_found(&mut client, "invoice").len(), 1);
    let failures = match client.ok(Body::Failures { limit: 10 }) {
        ReplyBody::Failures { failures } => failures,
        other => panic!("{other:?}"),
    };
    assert!(
        failures
            .iter()
            .any(|f| f.job == "image_text" && f.path.ends_with("bad.png"))
    );
    assert!(!failures.iter().any(|f| f.path.ends_with("good.png")));
    engine.stop();
}

#[test]
fn a_panicking_reader_does_not_lose_the_reader_for_good() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(&docs.join("a_panics.png"), PANICS);
    save_picture(&docs.join("b_reads.png"), TEXT_ONE);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    assert_eq!(texts_found(&mut client, "quarterly").len(), 1);
    assert!(
        reader.loads.load(Ordering::SeqCst) >= 2,
        "the reader was loaded again after the panic"
    );
    let failures = match client.ok(Body::Failures { limit: 10 }) {
        ReplyBody::Failures { failures } => failures,
        other => panic!("{other:?}"),
    };
    assert_eq!(failures.len(), 1, "only the panicking picture failed");
    assert!(failures[0].job == "image_text" && failures[0].path.ends_with("a_panics.png"));
    engine.stop();
}

#[test]
fn restarting_reads_only_what_is_missing_and_does_not_retry_failures() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(&docs.join("a.png"), TEXT_ONE);
    save_picture(&docs.join("bad.png"), FAILS);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    assert_eq!(reader.reads.load(Ordering::SeqCst), 2);
    drop(client);
    engine.stop();

    save_picture(&docs.join("c.png"), TEXT_TWO);
    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.wait_indexed(3);
    wait_settled(&mut client);
    assert_eq!(
        reader.reads.load(Ordering::SeqCst),
        1,
        "only the new picture is read"
    );
    assert_eq!(texts_found(&mut client, "invoice").len(), 1);
    engine.stop();

    // A new reader key reads the pictures again, failed ones too.
    let reader = FakeSource::new("v2");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.wait_indexed(3);
    wait_settled(&mut client);
    assert_eq!(
        reader.reads.load(Ordering::SeqCst),
        3,
        "the failed picture was tried again"
    );
    // The failed picture still has no text, so it has no row.
    assert_eq!(
        count(&home, "SELECT count(*) FROM image_text WHERE engine = 'v2'"),
        2
    );
    engine.stop();
}

#[test]
fn pictures_in_subfolders_are_read_and_a_removed_folder_takes_its_text() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(
        &docs.join("sub").join("deeper").join("nested.png"),
        TEXT_ONE,
    );

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    assert_eq!(texts_found(&mut client, "quarterly").len(), 1);

    client.ok(Body::RemoveFolder {
        path: docs.display().to_string(),
    });
    assert_eq!(count(&home, "SELECT count(*) FROM image_text"), 0);
    assert_eq!(count(&home, "SELECT count(*) FROM sections"), 0);
    engine.stop();
}

#[test]
fn a_missing_reader_blocks_its_pictures_and_they_are_not_work_left() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(&docs.join("pic.png"), TEXT_ONE);

    let reader = FakeSource::new("v1");
    reader.installed.store(false, Ordering::SeqCst);
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    set_folder(&mut client, &docs, true);
    wait_until("the picture to wait", WAIT, || {
        client.status().image_text.waiting == 1
    });
    let status = client.status();
    assert_eq!(status.image_text.model, "missing");
    assert_eq!(status.image_text.folders, 1);
    assert_eq!(status.waiting, 0, "blocked work is not left");
    assert!(
        status
            .problems
            .iter()
            .any(|p| p.contains("spotcast ocr setup"))
    );
    assert_eq!(reader.loads.load(Ordering::SeqCst), 0);

    reader.installed.store(true, Ordering::SeqCst);
    client.ok(Body::CheckModels);
    wait_settled(&mut client);
    assert_eq!(texts_found(&mut client, "quarterly").len(), 1);
    engine.stop();
}

#[test]
fn the_setting_for_photos_or_contents_switches_picture_text_off() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(&docs.join("pic.png"), TEXT_ONE);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    client.ok(Body::ChangeSettings {
        contents: None,
        photos: Some(false),
        battery: None,
        excluded: None,
        max_index_mb: None,
    });
    let before = reader.reads.load(Ordering::SeqCst);
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(reader.reads.load(Ordering::SeqCst), before);
    assert_eq!(client.status().image_text.waiting, 0);
    engine.stop();
}

/// Makes a picture too big to read: a sparse file one byte over the limit of `read_photo`.
fn make_too_large(path: &Path) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_len(spotcast_models::MAX_FILE_BYTES + 1).unwrap();
    drop(file);
}

#[test]
fn a_picture_made_too_large_loses_its_old_text_without_a_failed_job() {
    let home = Home::new();
    let docs = home.docs();
    let pic = docs.join("pic.png");
    save_picture(&pic, TEXT_ONE);
    stamp(&pic, 1);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    assert_eq!(texts_found(&mut client, "quarterly").len(), 1);

    make_too_large(&pic);
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    wait_settled(&mut client);
    assert!(
        texts_found(&mut client, "quarterly").is_empty(),
        "the old text no longer fits the file"
    );
    assert_eq!(count(&home, "SELECT count(*) FROM image_text"), 0);
    assert_eq!(
        count(
            &home,
            "SELECT count(*) FROM jobs WHERE kind = 'image_text' AND state = 'failed'"
        ),
        0,
        "the photo job reports this file, so the text job does not"
    );
    engine.stop();
}

#[test]
fn a_picture_that_cannot_be_read_keeps_its_text_but_loses_its_row_so_it_is_read_again() {
    // Root reads any file, so there is nothing to test then.
    let root = std::process::Command::new("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false);
    if root {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let docs = home.docs();
    let pic = docs.join("pic.png");
    save_picture(&pic, TEXT_ONE);
    stamp(&pic, 1);

    let reader = FakeSource::new("v1");
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    set_folder(&mut client, &docs, true);
    wait_settled(&mut client);
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);

    stamp(&pic, 2);
    fs::set_permissions(&pic, fs::Permissions::from_mode(0o000)).unwrap();
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    wait_settled(&mut client);
    assert_eq!(
        reader.reads.load(Ordering::SeqCst),
        1,
        "not readable, so not read"
    );
    assert_eq!(
        texts_found(&mut client, "quarterly").len(),
        1,
        "the text is kept"
    );
    assert_eq!(
        count(&home, "SELECT count(*) FROM image_text"),
        0,
        "no row: not known"
    );
    assert_eq!(
        count(
            &home,
            "SELECT count(*) FROM jobs WHERE kind = 'image_text' AND state = 'failed'"
        ),
        0
    );

    fs::set_permissions(&pic, fs::Permissions::from_mode(0o644)).unwrap();
    stamp(&pic, 3);
    client.ok(Body::Rescan {
        accept_empty: Some(docs.display().to_string()),
    });
    wait_settled(&mut client);
    assert_eq!(
        reader.reads.load(Ordering::SeqCst),
        2,
        "read once it is readable again"
    );
    assert_eq!(count(&home, "SELECT count(*) FROM image_text"), 1);
    engine.stop();
}

#[test]
fn a_missing_reader_is_a_problem_only_while_picture_text_is_switched_on() {
    let home = Home::new();
    let docs = home.docs();
    save_picture(&docs.join("pic.png"), TEXT_ONE);

    let reader = FakeSource::new("v1");
    reader.installed.store(false, Ordering::SeqCst);
    let engine = start(&home, &reader, &passages_on());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    set_folder(&mut client, &docs, true);
    wait_until("the picture to wait", WAIT, || {
        client.status().image_text.waiting == 1
    });
    let hint = |problems: &[String]| problems.iter().any(|p| p.contains("spotcast ocr setup"));
    assert!(hint(&client.status().problems));

    client.ok(Body::ChangeSettings {
        contents: None,
        photos: Some(false),
        battery: None,
        excluded: None,
        max_index_mb: None,
    });
    let status = client.status();
    assert!(
        !hint(&status.problems),
        "switched off is never a problem: {:?}",
        status.problems
    );
    assert_eq!(status.image_text.waiting, 0);

    client.ok(Body::ChangeSettings {
        contents: None,
        photos: Some(true),
        battery: None,
        excluded: None,
        max_index_mb: None,
    });
    assert!(hint(&client.status().problems));
    engine.stop();
}
