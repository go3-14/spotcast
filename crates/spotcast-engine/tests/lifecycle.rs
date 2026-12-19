//! Starting, stopping and starting again, with the real `spotcastd`.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use common::{Client, Home, process_is_gone, wait_until};
use spotcast_proto::{Body, ReplyBody};

fn mode(path: &std::path::Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn the_socket_folder_is_0700_and_the_files_are_0600() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("a.txt"), "alpha\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);

    assert_eq!(mode(&home.data()), 0o700);
    assert_eq!(mode(home.socket().parent().unwrap()), 0o700);
    assert_eq!(mode(&home.socket()), 0o600);
    assert_eq!(mode(&home.data().join("spotcast.db")), 0o600);
    assert_eq!(mode(&home.data().join("engine.lock")), 0o600);
    for suffix in ["-wal", "-shm"] {
        let file = home.data().join(format!("spotcast.db{suffix}"));
        if file.exists() {
            assert_eq!(mode(&file), 0o600, "{suffix}");
        }
    }
}

#[test]
fn a_second_engine_exits_with_3_and_the_first_keeps_working() {
    let home = Home::new();
    let _first = home.start();
    let second = home.command().output().unwrap();
    assert_eq!(second.status.code(), Some(3));
    let mut client = Client::connect(&home.socket());
    assert_eq!(client.search_names("anything"), Vec::<String>::new());
    assert!(home.socket().exists());
}

#[test]
fn the_message_of_a_second_engine_is_plain() {
    let home = Home::new();
    let _first = home.start();
    let out = home
        .command()
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "Spotcast is already running."
    );
}

#[test]
fn kill_9_then_start_again_replaces_the_stale_socket_and_loses_nothing() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("keepme.txt"), "persistent walrus\n").unwrap();
    let mut first = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    client.wait_for("walrus", &["keepme.txt"]);
    let pid = first.pid();
    first.kill();
    assert!(process_is_gone(pid));
    assert!(home.socket().exists(), "the socket file is left behind");

    let _second = home.start();
    let mut client = Client::connect(&home.socket());
    // No new scan is needed: the index was saved.
    assert_eq!(client.search_names("keepme"), ["keepme.txt"]);
    assert_eq!(client.search_names("walrus"), ["keepme.txt"]);
}

#[test]
fn sigterm_stops_the_engine_cleanly() {
    let home = Home::new();
    let mut daemon = home.start();
    let mut client = Client::connect(&home.socket());
    // A client is connected while it stops.
    client.search("x");
    let pid = daemon.pid();
    daemon.terminate();
    let status = daemon.wait_exit(Duration::from_secs(5));
    assert_eq!(status.code(), Some(0));
    assert!(!home.socket().exists());
    assert!(process_is_gone(pid));
}

#[test]
fn a_shutdown_request_stops_the_engine_and_a_restart_works() {
    let home = Home::new();
    let mut daemon = home.start();
    let mut client = Client::connect(&home.socket());
    assert!(matches!(
        client.ok(Body::Shutdown),
        ReplyBody::Done { count: None }
    ));
    let status = daemon.wait_exit(Duration::from_secs(5));
    assert_eq!(status.code(), Some(0));
    assert!(!home.socket().exists());
    let _again = home.start();
}

#[test]
fn a_file_in_the_way_of_the_socket_is_never_removed() {
    let home = Home::new();
    fs::create_dir_all(home.socket().parent().unwrap()).unwrap();
    fs::write(home.socket(), b"not a socket").unwrap();
    let out = home.command().output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(fs::read(home.socket()).unwrap(), b"not a socket");
}

#[test]
fn a_socket_path_that_is_too_long_is_refused_clearly() {
    let home = Home::new();
    let long = home.dir.path().join("a".repeat(120)).join("e.sock");
    let out = home
        .command()
        .env("SPOTCAST_SOCKET", &long)
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("SPOTCAST_SOCKET"));
}

#[test]
fn nothing_is_left_running_after_the_tests_stop_their_engines() {
    let home = Home::new();
    let mut daemon = home.start();
    let pid = daemon.pid();
    daemon.kill();
    wait_until("the process to go", Duration::from_secs(5), || {
        process_is_gone(pid)
    });
}

fn stops_when(remove: impl FnOnce(&Home)) {
    let home = Home::new();
    let mut daemon = home.start();
    let _client = Client::connect(&home.socket());
    remove(&home);
    let pid = daemon.pid();
    daemon.terminate();
    let status = daemon.wait_exit(Duration::from_secs(5));
    assert_eq!(status.code(), Some(0));
    assert!(process_is_gone(pid));
}

#[test]
fn stopping_works_when_the_socket_file_has_been_deleted() {
    stops_when(|home| fs::remove_file(home.socket()).unwrap());
}

#[test]
fn stopping_works_when_the_socket_folder_has_been_deleted() {
    stops_when(|home| fs::remove_dir_all(home.socket().parent().unwrap()).unwrap());
}
