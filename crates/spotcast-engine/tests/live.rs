//! The real `spotcastd` in a temp folder: indexing, and changes made while it runs.
#![cfg(unix)]

mod common;

use std::fs;

use common::{Client, Home};
use spotcast_proto::Body;

#[test]
fn add_search_edit_delete_and_remove() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("quarterly.txt"), "revenue grew a lot\n").unwrap();
    fs::write(docs.join("notes.txt"), "the zebra crossed the road\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());

    client.add_folder(&docs);
    client.wait_indexed(2);
    assert_eq!(client.search_names("quarterly"), ["quarterly.txt"]);
    let items = client.search("zebra");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "notes.txt");
    assert!(items[0].snippet_parts.iter().any(|p| p.hit));
    assert_eq!(items[0].line, Some(1));

    fs::write(docs.join("notes.txt"), "now about the giraffe\n").unwrap();
    client.wait_for("giraffe", &["notes.txt"]);
    client.wait_for("zebra", &[]);

    fs::remove_file(docs.join("notes.txt")).unwrap();
    client.wait_for("giraffe", &[]);
    client.wait_for("notes", &[]);

    let path = docs.to_str().unwrap().to_string();
    client.ok(Body::RemoveFolder { path });
    client.wait_for("quarterly", &[]);
    assert_eq!(client.status().folders, 0);
}

#[test]
fn files_made_renamed_and_removed_while_running() {
    let home = Home::new();
    let docs = home.docs();
    fs::write(docs.join("seed.txt"), "seed\n").unwrap();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);

    // Create.
    fs::write(docs.join("fresh.txt"), "contains mango\n").unwrap();
    client.wait_for("mango", &["fresh.txt"]);
    client.wait_for("fresh", &["fresh.txt"]);

    // Rename: the contents follow the file.
    fs::rename(docs.join("fresh.txt"), docs.join("renamed.txt")).unwrap();
    client.wait_for("fresh", &[]);
    client.wait_for("renamed", &["renamed.txt"]);
    client.wait_for("mango", &["renamed.txt"]);

    // A new folder that already holds files when it appears.
    let sub = docs.join("project");
    fs::create_dir_all(sub.join("deep")).unwrap();
    fs::write(sub.join("plan.txt"), "about papaya\n").unwrap();
    fs::write(sub.join("deep").join("more.txt"), "also papaya\n").unwrap();
    client.wait_for("papaya", &["more.txt", "plan.txt"]);

    // Delete a whole folder.
    fs::remove_dir_all(&sub).unwrap();
    client.wait_for("papaya", &[]);
    client.wait_for("plan", &[]);
    client.wait_for("renamed", &["renamed.txt"]);
}
