//! Applications in searches, and the usage that ranks them, through the socket, in process.
//! The application list is given by the test, so the system's applications are never read.
#![cfg(unix)]

mod common;

use std::sync::{Arc, Mutex};

use common::{Client, Home, WAIT, wait_until};
use spotcast_core::apps::App;
use spotcast_engine::apps::AppSource;
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_proto::{AppItem, Body, Reply, ReplyBody, encode_line, error_code};

fn app(id: &str, name: &str) -> App {
    App {
        id: id.to_string(),
        name: name.to_string(),
        generic_name: None,
        comment: None,
        keywords: Vec::new(),
        icon: None,
    }
}

/// A list the test can change while the engine runs.
fn live(list: Vec<App>) -> (Arc<Mutex<Vec<App>>>, AppSource) {
    let shared = Arc::new(Mutex::new(list));
    let source = shared.clone();
    (shared, Arc::new(move || source.lock().unwrap().clone()))
}

fn start(home: &Home, apps: AppSource) -> Engine {
    Engine::start_with_backend(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(home.models()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        apps,
    )
    .unwrap()
}

fn search_with_apps(client: &mut Client, query: &str) -> Vec<Reply> {
    client.request(Body::Search {
        query: query.to_string(),
        limit: 50,
        photos: false,
        apps: true,
    })
}

/// The applications of the final reply.
fn final_apps(client: &mut Client, query: &str) -> Vec<AppItem> {
    match search_with_apps(client, query).pop().unwrap().body {
        ReplyBody::Results {
            complete: true,
            apps,
            ..
        } => apps,
        other => panic!("not a complete result: {other:?}"),
    }
}

/// The one reply to a plain request. `ok` would panic on an error, which tests want to see.
fn reply_of(client: &mut Client, body: Body) -> ReplyBody {
    client.request(body).pop().unwrap().body
}

fn names(apps: &[AppItem]) -> Vec<&str> {
    apps.iter().map(|a| a.name.as_str()).collect()
}

/// Writes two files whose names match "report" equally well. Without usage the newer one,
/// `report-a.txt`, comes first. The times are fixed, so the order does not depend on how
/// fast the files are written.
fn write_reports(docs: &std::path::Path) {
    for (name, seconds) in [("report-a.txt", 2_000_000), ("report-b.txt", 1_000_000)] {
        let file = std::fs::File::create(docs.join(name)).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    }
}

#[test]
fn a_new_app_appears_in_a_running_engine_without_a_restart() {
    let home = Home::new();
    let (list, source) = live(vec![app("calc.desktop", "Calculator")]);
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    assert!(final_apps(&mut client, "beta").is_empty());

    list.lock().unwrap().push(app("beta.desktop", "Beta Tool"));
    assert!(matches!(
        reply_of(&mut client, Body::WarmUp),
        ReplyBody::Done { .. }
    ));
    wait_until("the new app is listed", WAIT, || {
        names(&final_apps(&mut client, "beta")) == ["Beta Tool"]
    });
    engine.stop();
}

#[test]
fn a_search_with_apps_asks_for_a_stale_list_and_uses_what_it_has() {
    let home = Home::new();
    let (list, source) = live(vec![app("one.desktop", "One")]);
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    wait_until("the first list is read", WAIT, || {
        names(&final_apps(&mut client, "one")) == ["One"]
    });
    list.lock().unwrap().push(app("two.desktop", "Two"));
    // The list is fresh, so this search does not reload it; the new app waits for 10 seconds.
    assert!(final_apps(&mut client, "two").is_empty());
    engine.stop();
}

#[test]
fn every_reply_of_an_apps_search_carries_the_apps_from_the_first() {
    let home = Home::new();
    let (_list, source) = live(vec![app("fire.desktop", "Fire")]);
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    let replies = search_with_apps(&mut client, "fire");
    assert!(!replies.is_empty());
    for reply in &replies {
        let ReplyBody::Results { apps, .. } = &reply.body else {
            panic!("not a result: {:?}", reply.body);
        };
        assert_eq!(names(apps), ["Fire"], "{:?}", reply.body);
    }
    engine.stop();
}

#[test]
fn at_most_eight_apps_and_an_empty_query_gives_eight() {
    let home = Home::new();
    let apps: Vec<App> = (0..10)
        .map(|i| app(&format!("tool{i}.desktop"), &format!("Tool {i}")))
        .collect();
    let (_list, source) = live(apps);
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    wait_until("the list is read", WAIT, || {
        final_apps(&mut client, "tool").len() == 8
    });
    assert_eq!(final_apps(&mut client, "").len(), 8);
    engine.stop();
}

#[test]
fn a_query_with_a_filter_gets_no_apps() {
    let home = Home::new();
    let (_list, source) = live(vec![app("fire.desktop", "Fire")]);
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    wait_until("the list is read", WAIT, || {
        final_apps(&mut client, "fire").len() == 1
    });
    assert!(final_apps(&mut client, "type:text fire").is_empty());
    assert!(final_apps(&mut client, "is:image fire").is_empty());
    engine.stop();
}

#[test]
fn used_apps_rank_higher_and_unknown_keys_are_not_found() {
    let home = Home::new();
    let (_list, source) = live(vec![app("a.desktop", "Fire A"), app("b.desktop", "Fire B")]);
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    wait_until("the list is read", WAIT, || {
        final_apps(&mut client, "fire").len() == 2
    });
    assert_eq!(
        names(&final_apps(&mut client, "fire")),
        ["Fire A", "Fire B"]
    );

    let used = |client: &mut Client, kind: &str, key: &str| {
        reply_of(
            client,
            Body::Used {
                kind: kind.into(),
                key: key.into(),
            },
        )
    };
    assert!(matches!(
        used(&mut client, "app", "b.desktop"),
        ReplyBody::Done { .. }
    ));
    assert_eq!(
        names(&final_apps(&mut client, "fire")),
        ["Fire B", "Fire A"]
    );

    match used(&mut client, "app", "../b.desktop") {
        ReplyBody::Error { code, .. } => assert_eq!(code, error_code::NOT_FOUND),
        other => panic!("expected not_found, got {other:?}"),
    }
    match used(&mut client, "folder", "b.desktop") {
        ReplyBody::Error { code, .. } => assert_eq!(code, error_code::INVALID),
        other => panic!("expected invalid, got {other:?}"),
    }
    engine.stop();
}

#[test]
fn an_opened_file_ranks_first_among_names_of_the_same_tier() {
    let home = Home::new();
    let docs = home.docs();
    write_reports(&docs);
    let (_list, source) = live(Vec::new());
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    wait_until("both names are found", WAIT, || {
        client.search_names("report").len() == 2
    });
    assert_eq!(
        client.search_names("report"),
        ["report-a.txt", "report-b.txt"]
    );

    let unknown = docs.join("missing.txt");
    match reply_of(
        &mut client,
        Body::Used {
            kind: "file".into(),
            key: unknown.to_string_lossy().into_owned(),
        },
    ) {
        ReplyBody::Error { code, .. } => assert_eq!(code, error_code::NOT_FOUND),
        other => panic!("expected not_found, got {other:?}"),
    }
    let opened = docs.join("report-b.txt");
    assert!(matches!(
        reply_of(
            &mut client,
            Body::Used {
                kind: "file".into(),
                key: opened.to_string_lossy().into_owned(),
            },
        ),
        ReplyBody::Done { .. }
    ));
    assert_eq!(
        client.search_names("report"),
        ["report-b.txt", "report-a.txt"]
    );
    engine.stop();
}

#[test]
fn usage_of_files_in_a_removed_folder_is_forgotten() {
    let home = Home::new();
    let docs = home.docs();
    write_reports(&docs);
    let (_list, source) = live(Vec::new());
    let engine = start(&home, source.clone());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    let opened = docs.join("report-b.txt");
    client.ok(Body::Used {
        kind: "file".into(),
        key: opened.to_string_lossy().into_owned(),
    });
    assert_eq!(
        client.search_names("report"),
        ["report-b.txt", "report-a.txt"]
    );

    // The user takes the folder out. Its files are gone, and so is the usage of them.
    client.ok(Body::RemoveFolder {
        path: docs.to_string_lossy().into_owned(),
    });
    wait_until("the files are gone", WAIT, || {
        client.search_names("report").is_empty()
    });
    // Adding the folder again, in the same engine, the newer file comes first again.
    client.add_folder(&docs);
    client.wait_indexed(2);
    wait_until("both names are found again", WAIT, || {
        client.search_names("report").len() == 2
    });
    assert_eq!(
        client.search_names("report"),
        ["report-a.txt", "report-b.txt"]
    );
    engine.stop();

    // A restart loads the usage from the database, which must not have the row either.
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    wait_until("both names are found after a restart", WAIT, || {
        client.search_names("report").len() == 2
    });
    assert_eq!(
        client.search_names("report"),
        ["report-a.txt", "report-b.txt"]
    );
    engine.stop();
}

#[test]
fn a_search_without_apps_gets_exactly_the_old_reply() {
    let home = Home::new();
    let (_list, source) = live(vec![app("fire.desktop", "Fire")]);
    let engine = start(&home, source);
    let mut client = Client::connect(&home.socket());
    wait_until("the list is read", WAIT, || {
        final_apps(&mut client, "fire").len() == 1
    });
    // An old client sends no `apps` field, and gets no `apps` field back.
    client.send_raw(b"{\"id\":9,\"type\":\"search\",\"query\":\"fire\",\"limit\":50}\n");
    // The first reply may be a partial one. The last one is what the old client reads.
    let reply = loop {
        let reply = client.read();
        if matches!(reply.body, ReplyBody::Results { complete: true, .. }) {
            break reply;
        }
    };
    let line = String::from_utf8(encode_line(&reply)).unwrap();
    assert!(!line.contains("\"apps\""), "{line}");
    assert_eq!(
        line,
        "{\"id\":9,\"type\":\"results\",\"complete\":true,\"items\":[]}\n"
    );
    engine.stop();
}
