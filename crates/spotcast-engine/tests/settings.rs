//! Settings, excluded folders and progress, through the socket. Some tests run the real
//! `spotcastd`, so the system's folder watching is what finds changes. The one with a slow
//! text handler runs in process.
#![cfg(unix)]

mod common;

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use common::{Client, Home, WAIT, wait_until};
use spotcast_core::queue::{ClaimedJob, JobError, JobHandler, SaveFn};
use spotcast_core::text::TextHandler;
use spotcast_core::{Database, JobKind};
use spotcast_engine::photos::SiglipSource;
use spotcast_engine::query_model::{QueryModel, SiglipTextSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_proto::{Body, Reply, ReplyBody, SettingsInfo, error_code};

fn error_code_of(replies: Vec<Reply>) -> String {
    match replies.last().unwrap().body.clone() {
        ReplyBody::Error { code, .. } => code,
        other => panic!("expected an error, got {other:?}"),
    }
}

fn settings_of(client: &mut Client) -> SettingsInfo {
    match client.ok(Body::Settings) {
        ReplyBody::Settings { settings } => settings,
        other => panic!("{other:?}"),
    }
}

fn change(contents: Option<bool>, battery: Option<&str>, excluded: Option<Vec<String>>) -> Body {
    Body::ChangeSettings {
        contents,
        photos: None,
        battery: battery.map(str::to_string),
        excluded,
        max_index_mb: None,
    }
}

fn folder_state(client: &mut Client, path: &std::path::Path) -> String {
    match client.ok(Body::Folders) {
        ReplyBody::Folders { folders } => {
            folders
                .into_iter()
                .find(|f| f.path == path.to_str().unwrap())
                .expect("the folder is chosen")
                .state
        }
        other => panic!("{other:?}"),
    }
}

/// A text handler that is slow, so that text work is still running while the test looks.
struct SlowText {
    text: TextHandler,
}

impl JobHandler for SlowText {
    fn kind(&self) -> JobKind {
        JobKind::Text
    }

    fn max_batch(&self) -> usize {
        1
    }

    fn run(&self, jobs: &[ClaimedJob]) -> Vec<std::result::Result<SaveFn, JobError>> {
        std::thread::sleep(Duration::from_millis(150));
        self.text.run(jobs)
    }
}

#[test]
fn names_are_found_and_the_time_left_is_known_while_text_work_goes_on() {
    let home = Home::new();
    let docs = home.docs();
    for i in 0..30 {
        fs::write(docs.join(format!("note-{i:02}.txt")), format!("text {i}\n")).unwrap();
    }
    fs::write(docs.join("lemon-name.txt"), "contents\n").unwrap();
    let models = home.models();
    let engine = Engine::start_with_text(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(models.clone()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(SiglipSource::new(Some(models.clone()))),
        Arc::new(QueryModel::new(
            Arc::new(SiglipTextSource::new(Some(models))),
            Duration::from_secs(600),
        )),
        Arc::new(Vec::new),
        |db: Arc<Database>| {
            Arc::new(SlowText {
                text: TextHandler::new(db),
            })
        },
    )
    .unwrap();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);

    // The name is found long before the 31 slow text jobs are done.
    client.wait_for("lemon", &["lemon-name.txt"]);
    let status = client.status();
    assert!(
        status.waiting + status.retrying + status.running > 0,
        "{status:?}"
    );

    // Once enough jobs have finished, the time left is measured and reported.
    wait_until("a time estimate", WAIT, || {
        let s = client.status();
        s.progress.text.done >= 20 && s.progress.text.seconds_left.is_some()
    });
    let status = client.status();
    assert!(status.progress.text.left > 0, "{status:?}");
    assert_eq!(status.progress.photos.seconds_left, None);
    wait_until("all text done", WAIT, || {
        let s = client.status();
        s.waiting + s.retrying + s.running == 0 && s.files == 31
    });
    drop(client);
    engine.stop();
}

#[test]
fn settings_have_defaults_change_only_as_asked_and_survive_a_restart() {
    let home = Home::new();
    let docs = home.docs();
    let mut daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);

    let defaults = settings_of(&mut client);
    assert_eq!(
        defaults,
        SettingsInfo {
            contents: true,
            photos: true,
            battery: "slow".into(),
            excluded: Vec::new(),
            max_index_mb: None,
        }
    );

    let ReplyBody::Settings { settings } = client.ok(change(Some(false), Some("pause"), None))
    else {
        panic!("not a settings reply")
    };
    assert!(!settings.contents && settings.photos);
    assert_eq!(settings.battery, "pause");

    // A bad value changes nothing, not even the good field in the same message.
    let bad = client.request(change(Some(true), Some("sometimes"), None));
    assert_eq!(error_code_of(bad), error_code::INVALID);
    let bad = client.request(change(None, None, Some(vec!["relative/x".into()])));
    assert_eq!(error_code_of(bad), error_code::INVALID);
    let dotdot = docs.join("..").join("x");
    let bad = client.request(change(
        None,
        None,
        Some(vec![dotdot.to_str().unwrap().to_string()]),
    ));
    assert_eq!(error_code_of(bad), error_code::INVALID);
    let whole = client.request(change(
        None,
        None,
        Some(vec![docs.to_str().unwrap().to_string()]),
    ));
    assert_eq!(error_code_of(whole), error_code::INVALID);
    assert_eq!(settings_of(&mut client), settings);

    drop(client);
    daemon.terminate();
    daemon.wait_exit(WAIT);
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    assert_eq!(settings_of(&mut client), settings);
}

#[test]
fn text_stays_queued_while_contents_are_off_and_goes_on_when_on_again() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("a.txt"), "lemon\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.ok(change(Some(false), None, None));
    client.add_folder(&docs);

    client.wait_for("a.txt", &["a.txt"]);
    let status = client.status();
    // Switched off is not work left, and not a problem.
    assert_eq!(
        status.waiting + status.retrying + status.running,
        0,
        "{status:?}"
    );
    assert_eq!(status.progress.text.left, 0);
    assert!(status.problems.is_empty(), "{:?}", status.problems);
    assert!(client.search("lemon").is_empty());

    client.ok(change(Some(true), None, None));
    client.wait_indexed(1);
    client.wait_for("lemon", &["a.txt"]);
}

#[test]
fn an_excluded_folder_is_left_out_even_for_new_files_and_comes_back_when_included() {
    let home = Home::new();
    let docs = home.docs();
    let private = docs.join("private");
    fs::create_dir_all(&private).unwrap();
    fs::write(docs.join("keep.txt"), "keep\n").unwrap();
    fs::write(private.join("b.txt"), "secret\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(2);
    client.wait_for("secret", &["b.txt"]);

    let private_text = private.to_str().unwrap().to_string();
    client.ok(change(None, None, Some(vec![private_text.clone()])));
    client.wait_indexed(1);
    assert!(client.search("secret").is_empty());
    assert_eq!(
        settings_of(&mut client).excluded,
        vec![private_text.clone()]
    );

    // The watcher is running. A new file in the excluded folder never appears, while a file
    // outside it does, which shows the change was seen.
    fs::write(private.join("new-secret.txt"), "hidden\n").unwrap();
    fs::write(docs.join("visible.txt"), "visible\n").unwrap();
    client.wait_for("visible", &["visible.txt"]);
    assert!(client.search("hidden").is_empty());
    assert!(client.search("new-secret").is_empty());

    // Brought back: the files in it come back by a rescan.
    client.ok(change(None, None, Some(Vec::new())));
    client.wait_indexed(4);
    client.wait_for("new-secret", &["new-secret.txt"]);
    wait_until("b.txt is back", WAIT, || {
        client.search_names("secret").iter().any(|n| n == "b.txt")
    });
}

#[test]
fn excluding_the_only_contents_of_a_folder_does_not_make_it_look_empty() {
    let home = Home::new();
    let docs = home.docs();
    let private = docs.join("private");
    fs::create_dir_all(&private).unwrap();
    fs::write(private.join("b.txt"), "secret\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);

    client.ok(change(
        None,
        None,
        Some(vec![private.to_str().unwrap().to_string()]),
    ));
    client.wait_indexed(0);
    assert_eq!(folder_state(&mut client, &docs), "ready");
    let status = client.status();
    assert!(status.problems.is_empty(), "{:?}", status.problems);

    // An excluded folder that does not exist yet is allowed too.
    let ghost = docs.join("not-yet");
    client.ok(change(
        None,
        None,
        Some(vec![
            private.to_str().unwrap().to_string(),
            ghost.to_str().unwrap().to_string(),
        ]),
    ));
    assert_eq!(settings_of(&mut client).excluded.len(), 2);
}
