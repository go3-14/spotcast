//! The index size limit through the socket of the real `spotcastd`: held text keeps its
//! names searchable, the status and problem say so, raising or removing the limit lets the
//! work go on, and a restart while full holds again.
#![cfg(unix)]

mod common;

use std::fs;

use common::{Client, Home, WAIT, wait_until};
use spotcast_core::Database;
use spotcast_proto::{Body, StatusInfo};

const MB: u64 = 1024 * 1024;

/// A home folder on disk, not in `/tmp`, because the padding below is large. It lives in
/// `/var/tmp`, since the socket path must be short: a folder in the build tree is too long.
fn home() -> Home {
    let root = if std::path::Path::new("/var/tmp").is_dir() {
        std::path::PathBuf::from("/var/tmp")
    } else {
        std::env::temp_dir()
    };
    let dir = tempfile::Builder::new()
        .prefix("spotcast-limit")
        .tempdir_in(root)
        .unwrap();
    Home { dir }
}

fn set_limit(client: &mut Client, mb: Option<u64>) {
    client.ok(Body::ChangeSettings {
        contents: None,
        photos: None,
        battery: None,
        excluded: None,
        max_index_mb: Some(mb),
    });
}

/// Adds `mb` megabytes of pages to the index, as rows that no file uses. Only the size of
/// the index matters to the limit, so this stands in for a large index without the hours
/// it would take to index that much text.
fn seed_padding(home: &Home, mb: u64) {
    let db = Database::open(&home.data().join("spotcast.db")).unwrap();
    db.write(|tx| {
        tx.execute_batch("CREATE TABLE IF NOT EXISTS padding (x BLOB)")?;
        tx.execute(
            "INSERT INTO padding (x) VALUES (zeroblob(?1))",
            [i64::try_from(mb * MB).unwrap()],
        )?;
        Ok(())
    })
    .unwrap();
}

fn drop_padding(home: &Home) {
    let db = Database::open(&home.data().join("spotcast.db")).unwrap();
    db.write(|tx| {
        tx.execute("DELETE FROM padding", [])?;
        Ok(())
    })
    .unwrap();
}

fn status_of(client: &mut Client) -> StatusInfo {
    client.status()
}

const SENTENCE: &str = "The index has reached its limit of 100 MB, so new files are found by name only. \
     Raise the limit in the settings, or remove a folder.";

#[test]
fn a_full_index_finds_names_holds_text_and_says_so_until_the_limit_is_raised() {
    let home = home();
    let daemon = home.start();
    let mut client = Client::connect(&home.socket());
    let docs = home.docs();
    fs::write(docs.join("alpha.txt"), "zebra words in the body").unwrap();
    fs::write(docs.join("beta.txt"), "nothing special").unwrap();

    set_limit(&mut client, Some(100));
    seed_padding(&home, 101);
    client.add_folder(&docs);
    wait_until("the names to be found", WAIT, || {
        client.search_names("alpha") == ["alpha.txt"]
    });
    wait_until("the scan to finish", WAIT, || {
        let s = status_of(&mut client);
        s.files == 2 && !s.scanning
    });

    let status = status_of(&mut client);
    assert!(status.index.full, "{status:?}");
    assert_eq!(status.index.limit, Some(100 * MB));
    assert!(status.index.bytes >= 100 * MB, "{status:?}");
    assert!(
        status.problems.contains(&SENTENCE.to_string()),
        "{:?}",
        status.problems
    );
    // Held work is neither waiting nor failed, and gives no time left.
    assert_eq!((status.waiting, status.retrying, status.failed), (0, 0, 0));
    assert_eq!(status.progress.text.left, 0);
    assert_eq!(status.progress.text.seconds_left, None);
    // The text was never read, so its words find nothing.
    assert!(client.search_names("zebra").is_empty());

    // Raising the limit lets the held text go on by itself.
    set_limit(&mut client, Some(2000));
    wait_until("the text to be searchable", WAIT, || {
        client.search_names("zebra") == ["alpha.txt"]
    });
    let status = status_of(&mut client);
    assert!(!status.index.full);
    assert_eq!(status.index.limit, Some(2000 * MB));
    assert!(
        !status
            .problems
            .iter()
            .any(|p| p.contains("reached its limit"))
    );

    // Removing the limit leaves the index without one.
    set_limit(&mut client, None);
    let status = status_of(&mut client);
    assert_eq!(status.index.limit, None);
    assert!(!status.index.full);
    drop(daemon);
}

#[test]
fn a_limit_below_the_size_holds_at_once_and_room_again_lets_new_files_be_read() {
    let home = home();
    let daemon = home.start();
    let mut client = Client::connect(&home.socket());
    let docs = home.docs();
    seed_padding(&home, 101);
    // The limit is below the size already in use: held at once, before any file is added.
    set_limit(&mut client, Some(100));
    assert!(status_of(&mut client).index.full);

    fs::write(docs.join("gamma.txt"), "omega letters").unwrap();
    client.add_folder(&docs);
    wait_until("the name to be found", WAIT, || {
        client.search_names("gamma") == ["gamma.txt"]
    });
    assert!(client.search_names("omega").is_empty());

    // Removing a folder is one of the fixes the problem names, but nothing is deleted to get
    // below the limit by itself. The padding stays, so the index stays full.
    drop_padding(&home);
    // With room again, the held work goes on without any change of setting.
    wait_until("room to come back", WAIT, || {
        !status_of(&mut client).index.full
    });
    wait_until("the held text to be searchable", WAIT, || {
        client.search_names("omega") == ["gamma.txt"]
    });
    drop(daemon);
}

#[test]
fn removing_a_folder_while_full_takes_its_names_away_and_the_index_stays_full() {
    let home = home();
    let daemon = home.start();
    let mut client = Client::connect(&home.socket());
    let docs = home.docs();
    fs::write(docs.join("delta.txt"), "text").unwrap();
    set_limit(&mut client, Some(100));
    seed_padding(&home, 101);
    client.add_folder(&docs);
    wait_until("the name to be found", WAIT, || {
        client.search_names("delta") == ["delta.txt"]
    });
    client.ok(Body::RemoveFolder {
        path: docs.to_str().unwrap().to_string(),
    });
    wait_until("the name to go", WAIT, || {
        client.search_names("delta").is_empty()
    });
    let status = status_of(&mut client);
    assert!(status.index.full);
    assert!(
        status
            .problems
            .iter()
            .any(|p| p.contains("reached its limit"))
    );
    drop(daemon);
}

#[test]
fn a_restart_while_full_is_full_at_once() {
    let home = home();
    let mut daemon = home.start();
    let mut client = Client::connect(&home.socket());
    set_limit(&mut client, Some(100));
    seed_padding(&home, 101);
    assert!(status_of(&mut client).index.full);
    daemon.terminate();
    wait_until("the engine to stop", WAIT, || {
        Client::try_connect(&home.socket()).is_none()
    });
    drop(daemon);

    let daemon = home.start();
    let mut client = Client::connect(&home.socket());
    let status = status_of(&mut client);
    assert!(status.index.full, "{status:?}");
    assert!(
        status
            .problems
            .iter()
            .any(|p| p.contains("reached its limit"))
    );
    drop(daemon);
}
