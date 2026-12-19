//! When the system's file watching cannot start, folders are still scanned.
#![cfg(unix)]

mod common;

use std::fs;

use common::{Client, Home};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_proto::Body;

fn failing_engine(home: &Home) -> Engine {
    Engine::start_with_backend(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(home.models()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(|_sink| Err(spotcast_core::Error::Invalid("no watches left".into()))),
        spotcast_engine::apps::fixed_apps(Vec::new()),
    )
    .unwrap()
}

#[test]
fn folders_are_indexed_and_the_problem_is_shown() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("alpha.txt"), "contains pomegranate\n").unwrap();
    fs::write(docs.join("beta.txt"), "other words\n").unwrap();
    let engine = failing_engine(&home);
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);

    // From the moment the folder is added, the status never claims to be done while
    // the files are still unknown.
    loop {
        let s = client.status();
        if !s.scanning && s.waiting + s.retrying + s.running == 0 {
            assert_eq!(s.files, 2, "reported idle too early: {s:?}");
            break;
        }
    }
    client.wait_indexed(2);
    assert_eq!(client.search_names("alpha"), ["alpha.txt"]);
    assert_eq!(client.search_names("pomegranate"), ["alpha.txt"]);

    let status = client.status();
    assert!(
        status
            .problems
            .iter()
            .any(|p| p.contains("only found by the scan that runs every 30 minutes")),
        "{:?}",
        status.problems
    );
    assert!(status.unwatched > 0);

    // A new file is found by an ordinary rescan.
    fs::write(docs.join("gamma.txt"), "fresh\n").unwrap();
    client.ok(Body::Rescan { accept_empty: None });
    client.wait_for("gamma", &["gamma.txt"]);
    engine.stop();
}
