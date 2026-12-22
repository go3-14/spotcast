//! Passage vectors from start to finish, in process, with a fake text model.
#![cfg(unix)]

mod common;

use std::fs;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::{Client, Home, WAIT, wait_until};
use rusqlite::Connection;
use spotcast_core::Result as CoreResult;
use spotcast_core::passages::TokenCounter;
use spotcast_core::text::TextHandler;
use spotcast_core::watch::system_backend;
use spotcast_engine::passage_embed::{PassageModel, PassageModelSource};
use spotcast_engine::pdf::Child;
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, SiglipTextSource};
use spotcast_engine::{Config, Engine, ShutdownHandle, Sources};
use spotcast_proto::Body;

/// Words are tokens.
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

struct FakeText {
    embeds: Arc<AtomicUsize>,
}

impl PassageModel for FakeText {
    fn counter(&self) -> &dyn TokenCounter {
        &Words
    }

    fn exact_tokens(&self, text: &str) -> Result<usize, String> {
        Ok(text.split_whitespace().count())
    }

    fn prefix_tokens(&self) -> usize {
        2
    }

    fn embed(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        self.embeds.fetch_add(passages.len(), Ordering::SeqCst);
        Ok(passages
            .iter()
            .map(|p| vec![1.0, p.len() as f32 + 1.0, 0.5])
            .collect())
    }
}

/// A passage model that counts its loads, and can be made to be installed or not.
struct FakePassages {
    installed: Arc<AtomicBool>,
    embeds: Arc<AtomicUsize>,
}

impl PassageModelSource for FakePassages {
    fn key(&self) -> &str {
        "fake-text/v1"
    }

    fn installed(&self) -> bool {
        self.installed.load(Ordering::SeqCst)
    }

    fn load(&self) -> Result<Box<dyn PassageModel>, String> {
        Ok(Box::new(FakeText {
            embeds: self.embeds.clone(),
        }))
    }
}

/// No photo model, so that only text and passages are involved.
struct NoPhotos;

impl ImageModelSource for NoPhotos {
    fn installed(&self) -> bool {
        false
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        Err("no photo model in this test".to_string())
    }
}

fn start(home: &Home, passages: Arc<FakePassages>) -> Engine {
    let text = Arc::new(SiglipTextSource::new(Some(home.models())));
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
            passage_models: passages,
            meaning_model: Arc::new(QueryModel::new(
                Arc::new(SiglipTextSource::new(Some(home.models()))),
                Duration::from_secs(600),
            )),
        },
    )
    .unwrap()
}

fn db(home: &Home) -> Connection {
    Connection::open(home.data().join("spotcast.db")).unwrap()
}

fn count(home: &Home, sql: &str) -> i64 {
    db(home).query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn a_text_file_gets_passage_vectors_in_the_background() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("notes.txt"), "alpha beta gamma\n\ndelta epsilon").unwrap();
    let passages = Arc::new(FakePassages {
        installed: Arc::new(AtomicBool::new(true)),
        embeds: Arc::new(AtomicUsize::new(0)),
    });
    let engine = start(&home, passages.clone());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    wait_until("the passages to be embedded", WAIT, || {
        count(&home, "SELECT count(*) FROM embedded_files WHERE done = 1") == 1
    });
    assert_eq!(
        count(
            &home,
            "SELECT count(*) FROM passage_vectors WHERE model = 'fake-text/v1'"
        ),
        1
    );
    assert_eq!(passages.embeds.load(Ordering::SeqCst), 1);
    let status = client.status();
    assert_eq!(status.meaning.waiting, 0);
    assert_eq!(status.meaning.model, "ready");
    assert_eq!(status.waiting, 0);
    assert!(status.problems.is_empty(), "{:?}", status.problems);
    engine.stop();
}

#[test]
fn without_the_model_passages_wait_and_check_models_starts_them() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("notes.txt"), "one two three").unwrap();
    let installed = Arc::new(AtomicBool::new(false));
    let passages = Arc::new(FakePassages {
        installed: installed.clone(),
        embeds: Arc::new(AtomicUsize::new(0)),
    });
    let engine = start(&home, passages.clone());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    wait_until("the passages to be waiting", WAIT, || {
        client.status().meaning.waiting == 1
    });
    let status = client.status();
    assert_eq!(status.meaning.model, "missing");
    assert_eq!(status.waiting, 0, "blocked meaning work is not text left");
    assert_eq!(count(&home, "SELECT count(*) FROM passage_vectors"), 0);
    assert_eq!(passages.embeds.load(Ordering::SeqCst), 0);

    installed.store(true, Ordering::SeqCst);
    client.ok(Body::CheckModels);
    wait_until("the passages to be embedded", WAIT, || {
        count(&home, "SELECT count(*) FROM embedded_files WHERE done = 1") == 1
    });
    assert_eq!(client.status().meaning.waiting, 0);
    engine.stop();
}
