//! The engine takes connections before it opens the index, so that a client waits through
//! the long check after an unclean end instead of being told that nothing is running.
#![cfg(unix)]

mod common;

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use common::{Client, Home, WAIT};
use spotcast_core::queue::JobHandler;
use spotcast_core::text::TextHandler;
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, SiglipTextSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_platform::ipc::Stream;

struct NoPhotos;

impl ImageModelSource for NoPhotos {
    fn installed(&self) -> bool {
        false
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        Err("no photo model in this test".into())
    }
}

#[test]
fn a_client_that_connects_while_the_index_is_opened_is_answered_afterwards() {
    let home = Home::new();
    let config = Config {
        data_dir: home.data(),
        socket_path: home.socket(),
        private_socket_dir: true,
        models_dir: Some(home.dir.path().join("models")),
        home_dir: None,
    };
    let (opening, opened) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    let engine = std::thread::spawn(move || {
        let models = config.models_dir.clone();
        let query = QueryModel::new(
            Arc::new(SiglipTextSource::new(models)),
            Duration::from_secs(600),
        );
        Engine::start_with_text(
            config,
            ShutdownHandle::new(),
            Box::new(spotcast_core::watch::system_backend),
            Arc::new(NoPhotos),
            Arc::new(query),
            spotcast_engine::apps::fixed_apps(Vec::new()),
            // Called while the engine is still starting.
            move |db| {
                opening.send(()).unwrap();
                wait.recv_timeout(WAIT).unwrap();
                Arc::new(TextHandler::new(db)) as Arc<dyn JobHandler>
            },
        )
        .unwrap()
    });
    opened.recv_timeout(WAIT).unwrap();
    let early = Stream::connect(&home.socket());
    let client = early.is_ok().then(|| {
        let socket = home.socket();
        std::thread::spawn(move || Client::connect(&socket).status())
    });
    go_on.send(()).unwrap();
    let engine = engine.join().unwrap();
    assert!(early.is_ok(), "nobody listens while the engine starts");
    client.unwrap().join().unwrap();
    engine.stop();
    assert!(!home.socket().exists());
}

#[test]
fn a_start_that_fails_leaves_no_socket_behind() {
    let home = Home::new();
    std::fs::create_dir_all(home.data()).unwrap();
    std::fs::write(home.data().join("spotcast.db"), [7u8; 4096]).unwrap();
    let mut daemon = home.command().spawn().unwrap();
    assert!(!daemon.wait().unwrap().success());
    assert!(!home.socket().exists());
}
