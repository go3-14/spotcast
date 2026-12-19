//! Folder requests, pausing and what status says, with the real `spotcastd`.
#![cfg(unix)]

mod common;

use std::fs;

use common::{Client, Home, WAIT, wait_until};
use spotcast_proto::{Body, ReplyBody, error_code};

fn error_code_of(replies: Vec<spotcast_proto::Reply>) -> String {
    match replies.last().unwrap().body.clone() {
        ReplyBody::Error { code, .. } => code,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn folder_requests_and_their_errors() {
    let home = Home::new();
    let docs = home.docs();
    let inner = docs.join("inner");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("a.txt"), "a\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());

    let ReplyBody::Folder { folder } = client.ok(Body::AddFolder {
        path: docs.to_str().unwrap().to_string(),
    }) else {
        panic!("not a folder reply")
    };
    assert_eq!(folder.path, docs.to_str().unwrap());
    assert_eq!(folder.state, "new");

    let overlap = client.request(Body::AddFolder {
        path: inner.to_str().unwrap().to_string(),
    });
    assert_eq!(error_code_of(overlap), error_code::FOLDER_OVERLAP);

    let ReplyBody::Folders { folders } = client.ok(Body::Folders) else {
        panic!()
    };
    assert_eq!(folders.len(), 1);

    // A path with a trailing slash finds the same folder.
    let with_slash = format!("{}/", docs.to_str().unwrap());
    client.ok(Body::RemoveFolder { path: with_slash });
    let ReplyBody::Folders { folders } = client.ok(Body::Folders) else {
        panic!()
    };
    assert!(folders.is_empty());
}

#[test]
fn pause_resume_and_status() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("a.txt"), "lemon\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.ok(Body::Pause);
    assert!(client.status().paused);
    client.add_folder(&docs);
    // Names are found while the text work is paused.
    client.wait_for("a.txt", &["a.txt"]);
    assert_eq!(client.status().waiting, 1);
    assert!(client.search("lemon").is_empty());
    client.ok(Body::Resume);
    client.wait_indexed(1);
    client.wait_for("lemon", &["a.txt"]);
    let status = client.status();
    assert!(!status.paused);
    assert_eq!(status.files, 1);
    assert_eq!(status.folders, 1);
    assert!(status.problems.is_empty(), "{:?}", status.problems);

    let ReplyBody::Failures { failures } = client.ok(Body::Failures { limit: 10 }) else {
        panic!()
    };
    assert!(failures.is_empty());
    assert_eq!(
        client.ok(Body::RetryFailed),
        ReplyBody::Done { count: Some(0) }
    );
}

#[test]
fn an_emptied_folder_is_kept_and_reported_until_the_user_accepts_it() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("one.txt"), "1\n").unwrap();
    fs::write(docs.join("two.txt"), "2\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);

    fs::remove_file(docs.join("one.txt")).unwrap();
    fs::remove_file(docs.join("two.txt")).unwrap();
    client.ok(Body::Rescan { accept_empty: None });
    wait_until("the problem to be reported", WAIT, || {
        client
            .status()
            .problems
            .iter()
            .any(|p| p.contains("reads as empty"))
    });
    let status = client.status();
    let problem = status
        .problems
        .iter()
        .find(|p| p.contains("reads as empty"))
        .unwrap();
    assert!(
        problem.contains("spotcast rescan --accept-empty"),
        "{problem}"
    );
    // Its entries are kept.
    assert_eq!(client.status().files, 2);
    assert_eq!(client.search_names("one"), ["one.txt"]);

    client.ok(Body::Rescan {
        accept_empty: Some(docs.to_str().unwrap().to_string()),
    });
    client.wait_indexed(0);
    assert!(client.search_names("one").is_empty());
    wait_until("the problem to go", WAIT, || {
        client.status().problems.is_empty()
    });
}

#[test]
fn accepting_empty_for_a_folder_that_cannot_be_read_is_an_error() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("a.txt"), "x\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    fs::remove_dir_all(&docs).unwrap();
    let replies = client.request(Body::Rescan {
        accept_empty: Some(docs.to_str().unwrap().to_string()),
    });
    let ReplyBody::Error { code, message } = &replies.last().unwrap().body else {
        panic!("{replies:?}");
    };
    assert_eq!(code, "unavailable");
    assert!(message.contains("cannot be read"), "{message}");
    // Nothing was forgotten.
    assert_eq!(client.status().files, 1);
}
