//! Checking indexed paths before an action runs on them (`resolve`), with the real `spotcastd`.
#![cfg(unix)]

mod common;

use std::fs;

use common::{Client, Home, WAIT, wait_until};
use spotcast_proto::{Body, FileRef, ReplyBody, ResultItem, error_code};

/// A file name that starts with a token, so that one search finds all of them.
const TOKEN: &str = "zebra";

fn resolve(client: &mut Client, file_id: i64, path: &str) -> ReplyBody {
    client
        .request(Body::Resolve {
            file_id,
            path: path.to_string(),
        })
        .pop()
        .unwrap()
        .body
}

fn expect_file(body: ReplyBody) -> FileRef {
    match body {
        ReplyBody::File { file } => file,
        other => panic!("wanted a file, got {other:?}"),
    }
}

fn expect_not_found(body: ReplyBody) {
    match body {
        ReplyBody::Error { code, .. } => assert_eq!(code, error_code::NOT_FOUND),
        other => panic!("wanted not_found, got {other:?}"),
    }
}

/// Searches until the file called `name` is in the results, and returns its item.
fn item_named(client: &mut Client, name: &str) -> ResultItem {
    let mut found = None;
    wait_until("the file to be searchable", WAIT, || {
        found = client
            .search(TOKEN)
            .into_iter()
            .find(|item| item.name == name);
        found.is_some()
    });
    found.unwrap()
}

/// Starts an engine with one chosen folder holding `names`, and waits until all are indexed.
fn indexed(names: &[&str]) -> (Home, common::Daemon, Client, std::path::PathBuf) {
    let home = Home::new();
    let docs = home.docs();
    for name in names {
        fs::write(docs.join(name), "zebra text\n").unwrap();
    }
    let daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(names.len() as u64);
    (home, daemon, client, docs)
}

#[test]
fn an_indexed_file_resolves_with_its_id_path_and_kind() {
    let (_home, _daemon, mut client, docs) = indexed(&["zebra.txt"]);
    let item = item_named(&mut client, "zebra.txt");
    let file = expect_file(resolve(&mut client, item.id, &item.path));
    assert_eq!(file.id, item.id);
    assert_eq!(file.path, docs.join("zebra.txt").to_str().unwrap());
    assert_eq!(file.kind, "text");
    assert!(file.exists);
}

#[test]
fn the_id_and_the_path_must_belong_to_the_same_file() {
    let (_home, _daemon, mut client, _docs) = indexed(&["zebra one.txt", "zebra two.txt"]);
    let one = item_named(&mut client, "zebra one.txt");
    let two = item_named(&mut client, "zebra two.txt");
    expect_not_found(resolve(&mut client, one.id, &two.path));
    expect_not_found(resolve(&mut client, two.id, &one.path));
    expect_file(resolve(&mut client, two.id, &two.path));
}

#[test]
fn paths_outside_the_folders_and_dot_dot_paths_fail() {
    let (home, _daemon, mut client, docs) = indexed(&["zebra.txt"]);
    let item = item_named(&mut client, "zebra.txt");

    // A file that exists but is not in any chosen folder, with an indexed id.
    let outside = home.dir.path().join("outside").join("zebra.txt");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(&outside, "not indexed\n").unwrap();
    expect_not_found(resolve(&mut client, item.id, outside.to_str().unwrap()));

    // The same file reached through `..` is a different string, so it does not match.
    let dotted = format!("{}/../docs/zebra.txt", docs.display());
    expect_not_found(resolve(&mut client, item.id, &dotted));
    // A relative path never matches a stored one.
    expect_not_found(resolve(&mut client, item.id, "zebra.txt"));
}

#[test]
fn a_file_in_a_removed_folder_fails() {
    let (_home, _daemon, mut client, docs) = indexed(&["zebra.txt"]);
    let item = item_named(&mut client, "zebra.txt");
    client.ok(Body::RemoveFolder {
        path: docs.to_str().unwrap().to_string(),
    });
    expect_not_found(resolve(&mut client, item.id, &item.path));
}

#[test]
fn a_deleted_file_that_is_still_indexed_reports_exists_false() {
    let (_home, _daemon, mut client, docs) = indexed(&["zebra.txt"]);
    let item = item_named(&mut client, "zebra.txt");
    fs::remove_file(docs.join("zebra.txt")).unwrap();
    // The watcher waits for 300 ms of quiet before a scan removes the entry, so this
    // request is answered while the entry is still there.
    let file = expect_file(resolve(&mut client, item.id, &item.path));
    assert!(!file.exists);
    assert_eq!(file.id, item.id);
}

#[test]
fn names_with_spaces_quotes_dashes_and_symbols_resolve() {
    let names = [
        "zebra -leading dash.txt",
        "zebra it's \"quoted\".txt",
        "zebra a b c.txt",
        "zebra [x] {y} 100%.txt",
        "zebra #hash ?query.txt",
        "zebra ünï 文件.txt",
    ];
    let (_home, _daemon, mut client, docs) = indexed(&names);
    for name in names {
        let item = item_named(&mut client, name);
        let file = expect_file(resolve(&mut client, item.id, &item.path));
        assert_eq!(file.path, docs.join(name).to_str().unwrap(), "{name}");
        assert!(file.exists, "{name}");
    }
}

#[test]
fn a_path_with_a_leading_dash_is_only_looked_up_never_run() {
    // Resolve is a lookup. A dash-led path is simply not stored, and nothing is started.
    let (_home, _daemon, mut client, _docs) = indexed(&["zebra.txt"]);
    let item = item_named(&mut client, "zebra.txt");
    expect_not_found(resolve(&mut client, item.id, "--help"));
}
