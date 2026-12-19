//! End to end tests with the operating system's own watcher.

mod watch_common;

use std::fs;
use std::time::{Duration, Instant};

use spotcast_core::watch::WatchOptions;
use watch_common::{Harness, wait_for};

/// Runs create, edit, rename and delete, and returns the delay of each. Fails if one
/// takes longer than `limit`.
fn change_delays(limit: Duration) -> Vec<(&'static str, Duration)> {
    let h = Harness::new();
    h.write("sub/keep.txt", "keep");
    let watcher = h.start(WatchOptions::default());
    wait_for("the first scan and the watches", || {
        h.has("sub/keep.txt") && watcher.status().watched >= 2
    });
    let mut delays = Vec::new();
    let mut step = |name: &'static str, act: &dyn Fn(), done: &dyn Fn() -> bool| {
        act();
        let delay = wait_for(name, done);
        assert!(delay < limit, "{name} took {delay:?}");
        delays.push((name, delay));
    };
    step(
        "create",
        &|| {
            h.write("sub/new.txt", "one");
        },
        &|| h.has("sub/new.txt"),
    );
    step(
        "edit",
        &|| {
            h.write("sub/new.txt", "one and more");
        },
        &|| h.size_of("sub/new.txt") == Some(12),
    );
    step(
        "rename",
        &|| fs::rename(h.path("sub/new.txt"), h.path("sub/renamed.txt")).unwrap(),
        &|| h.has("sub/renamed.txt") && !h.has("sub/new.txt"),
    );
    step(
        "delete",
        &|| fs::remove_file(h.path("sub/renamed.txt")).unwrap(),
        &|| !h.has("sub/renamed.txt"),
    );
    watcher.stop();
    delays
}

#[test]
fn create_edit_rename_and_delete_show_up() {
    for (name, delay) in change_delays(Duration::from_secs(10)) {
        println!("{name}: {delay:?}");
    }
}

#[test]
#[ignore = "strict timing; run alone on an idle machine"]
fn create_edit_rename_and_delete_show_up_within_two_seconds() {
    change_delays(Duration::from_secs(2));
}

#[test]
fn a_thousand_files_created_in_a_burst() {
    let h = Harness::new();
    h.write("keep.txt", "k");
    let watcher = h.start(WatchOptions::default());
    wait_for("watches", || {
        watcher.status().watched >= 1 && h.has("keep.txt")
    });
    let start = Instant::now();
    for i in 0..1_000 {
        h.write(&format!("burst/f{}/n{i}.txt", i % 10), "x");
    }
    wait_for("all files", || h.count() >= 1_000 + 12);
    println!("1000 files after {:?}", start.elapsed());
    watcher.stop();
}

#[test]
fn a_folder_tree_moved_in_from_outside() {
    let h = Harness::new();
    h.write("keep.txt", "k");
    let outside = h.base.join("outside");
    for i in 0..30 {
        let dir = outside.join(format!("a{}/b{}", i % 3, i % 5));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("f{i}.txt")), "x").unwrap();
    }
    let watcher = h.start(WatchOptions::default());
    wait_for("watches", || {
        watcher.status().watched >= 1 && h.has("keep.txt")
    });
    fs::rename(&outside, h.path("arrived")).unwrap();
    wait_for("the whole tree", || {
        h.has("arrived/a2/b4/f29.txt") && h.has("arrived/a0/b0/f0.txt")
    });
    // A change deep inside the moved tree is noticed too.
    h.write("arrived/a1/b1/late.txt", "late");
    wait_for("a change inside", || h.has("arrived/a1/b1/late.txt"));
    watcher.stop();
}

#[test]
fn a_renamed_folder_still_reports_changes_inside_it() {
    let h = Harness::new();
    h.write("before/inner/f.txt", "f");
    let watcher = h.start(WatchOptions::default());
    wait_for("watches", || watcher.status().watched >= 3);
    let id = h.id_of("before/inner/f.txt").unwrap();
    fs::rename(h.path("before"), h.path("after")).unwrap();
    wait_for("the rename", || h.has("after/inner/f.txt"));
    assert_eq!(h.id_of("after/inner/f.txt"), Some(id));
    h.write("after/inner/g.txt", "g");
    wait_for("a file in the renamed folder", || {
        h.has("after/inner/g.txt")
    });
    // And a folder made again at the old name is watched.
    h.write("before/x.txt", "x");
    wait_for("the old name used again", || h.has("before/x.txt"));
    h.write("before/y.txt", "y");
    wait_for("a change in it", || h.has("before/y.txt"));
    watcher.stop();
}

#[test]
fn a_folder_deleted_and_made_again_keeps_working() {
    let h = Harness::new();
    h.write("d/f.txt", "f");
    // A chosen folder that turns empty is kept as it was, so something stays in it.
    h.write("keep.txt", "k");
    let watcher = h.start(WatchOptions::default());
    wait_for("watches", || watcher.status().watched >= 2);
    fs::remove_dir_all(h.path("d")).unwrap();
    wait_for("removal", || !h.has("d"));
    fs::create_dir_all(h.path("d")).unwrap();
    wait_for("the empty folder", || h.has("d"));
    h.write("d/g.txt", "g");
    wait_for("a file in the new folder", || h.has("d/g.txt"));
    watcher.stop();
}

#[test]
fn reading_files_does_not_start_scans() {
    let h = Harness::new();
    h.write("a.txt", "some text");
    let watcher = h.start(WatchOptions::default());
    wait_for("watches", || {
        h.has("a.txt") && watcher.status().watched >= 1
    });
    std::thread::sleep(Duration::from_millis(300));
    let before = h.scans.load(std::sync::atomic::Ordering::SeqCst);
    for _ in 0..20 {
        let _ = fs::read(h.path("a.txt")).unwrap();
        let _ = fs::read_dir(&h.root).unwrap().count();
    }
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(!watcher.status().scanning);
    assert_eq!(h.scans.load(std::sync::atomic::Ordering::SeqCst), before);
    watcher.stop();
}
