//! Watcher logic, tested with a backend that sends only the events a test gives it.

mod watch_common;

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use spotcast_core::FolderState;
use spotcast_core::watch::{WatchEvent, WatchOptions};
use watch_common::{Fake, Harness, Op, quick, wait_for};

#[test]
fn changes_between_a_scan_and_the_watch_are_found() {
    let h = Harness::new();
    h.write("a/one.txt", "1");
    let (late, root) = (h.path("late"), h.root.clone());
    let fake = Fake::new();
    let made = Arc::new(AtomicUsize::new(0));
    let counter = made.clone();
    fake.set_hook(move |path| {
        // The first time the chosen folder is watched, a new folder with a file in it
        // appears, and no event can tell, because nothing is watched yet.
        if path == root && counter.fetch_add(1, Ordering::SeqCst) == 0 {
            fs::create_dir_all(late.join("deep")).unwrap();
            fs::write(late.join("deep/new.txt"), "n").unwrap();
        }
    });
    let watcher = h.start_fake(quick(), &fake);
    wait_for("the late file", || h.has("late/deep/new.txt"));
    // The new folders are watched too, so the next change in them raises an event.
    wait_for("watches on the new folders", || {
        fake.is_watched(&h.path("late")) && fake.is_watched(&h.path("late/deep"))
    });
    watcher.stop();
}

#[test]
fn a_new_folder_with_files_inside_is_found_from_one_event() {
    let h = Harness::new();
    h.write("keep.txt", "k");
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("start", || fake.is_watched(&h.root));
    for rel in ["clone/a.txt", "clone/src/b.rs", "clone/src/deep/c.md"] {
        h.write(rel, rel);
    }
    fake.changed(&h.path("clone"));
    wait_for("the whole tree", || h.has("clone/src/deep/c.md"));
    assert!(h.has("clone/a.txt") && h.has("clone/src/b.rs"));
    wait_for("watches", || fake.is_watched(&h.path("clone/src/deep")));
    watcher.stop();
}

#[test]
fn a_renamed_folder_loses_its_old_watch_before_the_new_one_is_placed() {
    let h = Harness::new();
    h.write("old/sub/f.txt", "f");
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("start", || fake.is_watched(&h.path("old/sub")));
    let id = h.id_of("old/sub/f.txt").unwrap();

    fs::rename(h.path("old"), h.path("new")).unwrap();
    fake.gone(&h.path("old"));
    fake.changed(&h.path("new"));
    wait_for("the new watches", || fake.is_watched(&h.path("new/sub")));

    assert!(!fake.is_watched(&h.path("old")) && !fake.is_watched(&h.path("old/sub")));
    let ops = fake.ops();
    let position = |op: Op| ops.iter().rposition(|o| *o == op).unwrap();
    let unwatch_old = position(Op::Unwatch(h.path("old")));
    let watch_new = position(Op::Watch(h.path("new")));
    assert!(unwatch_old < watch_new, "{ops:?}");
    // The files kept their ids, and a change inside the renamed folder is seen.
    assert_eq!(h.id_of("new/sub/f.txt"), Some(id));
    h.write("new/sub/g.txt", "g");
    fake.changed(&h.path("new/sub/g.txt"));
    wait_for("a file in the renamed folder", || h.has("new/sub/g.txt"));
    watcher.stop();
}

#[test]
fn a_folder_deleted_and_made_again_is_watched_again() {
    let h = Harness::new();
    h.write("d/f.txt", "f");
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("start", || fake.is_watched(&h.path("d")));
    let watches_of_d = || {
        fake.ops()
            .iter()
            .filter(|op| **op == Op::Watch(h.path("d")))
            .count()
    };
    assert_eq!(watches_of_d(), 1);

    fs::remove_dir_all(h.path("d")).unwrap();
    fs::create_dir_all(h.path("d")).unwrap();
    h.write("d/g.txt", "g");
    fake.gone(&h.path("d"));
    fake.changed(&h.path("d"));
    wait_for("a new watch", || watches_of_d() == 2);
    wait_for("the new file", || h.has("d/g.txt"));
    assert!(fake.is_watched(&h.path("d")));
    watcher.stop();
}

#[test]
fn a_folder_removed_while_watched_loses_its_watch_and_rows() {
    let h = Harness::new();
    h.write("gone/in/f.txt", "f");
    h.write("stay.txt", "s");
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("start", || fake.is_watched(&h.path("gone/in")));
    fs::remove_dir_all(h.path("gone")).unwrap();
    fake.gone(&h.path("gone/in"));
    fake.gone(&h.path("gone"));
    wait_for("rows removed", || !h.has("gone/in/f.txt") && !h.has("gone"));
    wait_for("watches removed", || !fake.is_watched(&h.path("gone")));
    assert!(fake.is_watched(&h.root));
    assert_eq!(watcher.status().unwatched, 0);
    watcher.stop();
}

#[test]
fn dropped_events_are_repaired_by_a_full_scan() {
    let h = Harness::new();
    h.write("a/x.txt", "x");
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("start", || fake.is_watched(&h.path("a")));
    h.write("a/silent.txt", "s");
    h.write("b/silent.txt", "s");
    fake.send(WatchEvent::Overflow);
    wait_for("both silent files", || {
        h.has("a/silent.txt") && h.has("b/silent.txt")
    });
    watcher.stop();
}

#[test]
fn a_backend_that_swallows_events_is_repaired_by_the_periodic_scan() {
    let h = Harness::new();
    h.write("a/x.txt", "x");
    let fake = Fake::new();
    fake.0.swallow.store(true, Ordering::SeqCst);
    let options = WatchOptions {
        rescan_every: Duration::from_millis(300),
        ..quick()
    };
    let watcher = h.start_fake(options, &fake);
    wait_for("start", || h.has("a/x.txt"));
    h.write("a/later.txt", "l");
    fake.changed(&h.path("a/later.txt"));
    wait_for("the periodic scan", || h.has("a/later.txt"));
    watcher.stop();
}

#[test]
fn rescan_scans_everything() {
    let h = Harness::new();
    h.write("a.txt", "a");
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("start", || h.has("a.txt"));
    h.write("quiet/b.txt", "b");
    watcher.rescan();
    wait_for("the rescan", || h.has("quiet/b.txt"));
    watcher.stop();
}

#[test]
fn the_watch_limit_is_reported_and_the_periodic_scan_covers_the_rest() {
    let h = Harness::new();
    for i in 0..6 {
        h.write(&format!("d{i}/f.txt"), "f");
    }
    let fake = Fake::new();
    fake.0.limit.store(3, Ordering::SeqCst);
    let watcher = h.start_fake(quick(), &fake);
    wait_for("the problem", || watcher.status().problem.is_some());
    let status = watcher.status();
    let problem = status.problem.unwrap();
    assert_eq!(status.watched, 3);
    assert_eq!(status.unwatched, 4, "seven folders with the chosen one");
    assert!(problem.contains("4 folders"), "{problem}");
    assert!(problem.contains("periodic scan"), "{problem}");
    assert!(problem.contains("fs.inotify.max_user_watches"), "{problem}");
    // It keeps running: a rescan still finds changes anywhere.
    h.write("d5/late.txt", "l");
    watcher.rescan();
    wait_for("a file in an unwatched folder", || h.has("d5/late.txt"));
    // Once there is room, the next full scan places the rest.
    fake.0.limit.store(usize::MAX, Ordering::SeqCst);
    watcher.rescan();
    wait_for("the problem to clear", || {
        let status = watcher.status();
        status.problem.is_none() && status.unwatched == 0 && status.watched == 7
    });
    watcher.stop();
}

#[test]
fn a_burst_of_events_is_one_scan() {
    let h = Harness::new();
    h.write("keep.txt", "k");
    let fake = Fake::new();
    let options = WatchOptions {
        quiet: Duration::from_millis(150),
        max_delay: Duration::from_secs(5),
        ..quick()
    };
    let watcher = h.start_fake(options, &fake);
    // Placing the watch is followed by one more scan, which must not be counted below.
    wait_for("start", || {
        let status = watcher.status();
        status.watched > 0 && !status.scanning
    });
    let before = h.scans.load(Ordering::SeqCst);
    for i in 0..300 {
        h.write(&format!("burst/f{i}.txt"), "x");
    }
    // All events at once, so a slow machine cannot split the burst.
    for i in 0..300 {
        fake.changed(&h.path(&format!("burst/f{i}.txt")));
        fake.changed(&h.path(&format!("burst/f{i}.txt")));
    }
    wait_for("all files", || h.has("burst/f299.txt"));
    std::thread::sleep(Duration::from_millis(400));
    // The folder itself, and its files: two scans at most (one for the new folder, one
    // for the watch placed on it), never one per event.
    let scans = h.scans.load(Ordering::SeqCst) - before;
    assert!((1..=2).contains(&scans), "{scans} scans");
    watcher.stop();
}

#[test]
fn many_dirty_folders_become_one_full_scan() {
    let h = Harness::new();
    h.write("keep.txt", "k");
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("start", || fake.is_watched(&h.root));
    // Never reported, so only a full scan can find it.
    h.write("hidden/away/silent.txt", "s");
    for i in 0..2_100 {
        fake.changed(&h.path(&format!("nowhere{i}/x")));
    }
    wait_for("the full scan", || h.has("hidden/away/silent.txt"));
    watcher.stop();
}

#[test]
fn a_folder_that_is_unavailable_comes_back_without_a_restart() {
    let h = Harness::new();
    h.write("a/x.txt", "x");
    let fake = Fake::new();
    let options = WatchOptions {
        retry_unavailable: Duration::from_millis(150),
        ..quick()
    };
    let watcher = h.start_fake(options, &fake);
    wait_for("start", || fake.is_watched(&h.path("a")));
    let away = h.base.join("away");
    fs::rename(&h.root, &away).unwrap();
    watcher.rescan();
    wait_for("unavailable", || h.state() == FolderState::Unavailable);
    wait_for("watches dropped", || fake.watch_count() == 0);
    assert!(h.has("a/x.txt"), "entries are kept");

    fs::rename(&away, &h.root).unwrap();
    h.write("a/back.txt", "b");
    wait_for("ready again", || h.state() == FolderState::Ready);
    wait_for("the new file", || h.has("a/back.txt"));
    wait_for("watches again", || fake.is_watched(&h.path("a")));
    watcher.stop();
}

#[test]
fn a_scan_error_does_not_end_the_thread() {
    let h = Harness::new();
    h.write("a.txt", "a");
    h.db.write(|tx| {
        tx.execute("ALTER TABLE files RENAME TO files_away", [])?;
        Ok(())
    })
    .unwrap();
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("the problem", || watcher.status().problem.is_some());
    let problem = watcher.status().problem.unwrap();
    assert!(problem.contains("seconds"), "{problem}");
    h.db.write(|tx| {
        tx.execute("ALTER TABLE files_away RENAME TO files", [])?;
        Ok(())
    })
    .unwrap();
    wait_for("recovery", || h.has("a.txt"));
    wait_for("the problem to clear", || {
        watcher.status().problem.is_none()
    });
    watcher.stop();
}

#[test]
fn events_that_arrive_during_a_scan_are_handled_after_it() {
    let h = Harness::new();
    h.write("a.txt", "a");
    let fake = Fake::new();
    let sender = fake.clone();
    let late = h.path("late.txt");
    let first = Arc::new(Mutex::new(true));
    let on_scan = Arc::new(move |_: &spotcast_core::scan::ScanReport| {
        // The thread is busy here. An event now must wait, not vanish.
        if std::mem::replace(&mut *first.lock().unwrap(), false) {
            fs::write(&late, "late").unwrap();
            sender.changed(&late);
        }
    });
    let watcher = h.start_fake_with(quick(), &fake, on_scan);
    wait_for("the late file", || h.has("late.txt"));
    watcher.stop();
}

#[test]
fn status_answers_while_a_scan_callback_is_blocked() {
    let h = Harness::new();
    h.write("a.txt", "a");
    let fake = Fake::new();
    let (entered_tx, entered_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let (entered_tx, release_rx) = (Mutex::new(entered_tx), Mutex::new(release_rx));
    let on_scan = Arc::new(move |_: &spotcast_core::scan::ScanReport| {
        let _ = entered_tx.lock().unwrap().send(());
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5));
    });
    let watcher = h.start_fake_with(quick(), &fake, on_scan);
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let asked = Instant::now();
    let _ = watcher.status();
    assert!(asked.elapsed() < Duration::from_millis(200));
    release_tx.send(()).unwrap();
    watcher.stop();
}

#[test]
fn a_flood_of_events_during_a_scan_is_bounded_and_repaired() {
    let h = Harness::new();
    h.write("a.txt", "a");
    let fake = Fake::new();
    let (entered_tx, entered_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let (entered_tx, release_rx) = (Mutex::new(entered_tx), Mutex::new(release_rx));
    let on_scan = Arc::new(move |_: &spotcast_core::scan::ScanReport| {
        let _ = entered_tx.lock().unwrap().send(());
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
    });
    let watcher = h.start_fake_with(quick(), &fake, on_scan);
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    h.write("silent/found.txt", "s");
    // More events than the queue holds. The ones past the limit are dropped.
    let path = h.path("flood/x");
    for _ in 0..250_000 {
        fake.changed(&path);
    }
    release_tx.send(()).unwrap();
    wait_for("the repairing scan", || h.has("silent/found.txt"));
    watcher.stop();
}

#[test]
fn stopping_during_a_long_scan_returns_promptly() {
    let h = Harness::new();
    for dir in 0..200 {
        for file in 0..150 {
            h.write(&format!("d{dir}/f{file}.txt"), "x");
        }
    }
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("the scan to begin", || watcher.status().scanning);
    let asked = Instant::now();
    watcher.stop();
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(1), "stop took {took:?}");
    assert!(h.count() < 30_200, "the scan should not have finished");
}

#[test]
fn folders_added_and_removed_are_taken_up() {
    let h = Harness::new();
    h.write("a.txt", "a");
    let fake = Fake::new();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("start", || fake.is_watched(&h.root));

    let second = h.base.join("second");
    fs::create_dir_all(&second).unwrap();
    fs::write(second.join("s.txt"), "s").unwrap();
    let added =
        h.db.write(|tx| spotcast_core::folders::add(tx, &second))
            .unwrap();
    watcher.folders_changed();
    let second = std::path::PathBuf::from(&added.path);
    let second_file = second.join("s.txt");
    wait_for("the new chosen folder", || h.has_path(&second_file));
    wait_for("its watch", || fake.is_watched(&second));

    h.db.write(|tx| spotcast_core::folders::remove(tx, added.id))
        .unwrap();
    watcher.folders_changed();
    wait_for("its watch to go", || !fake.is_watched(&second));
    watcher.stop();
}

fn whole_folder_fake() -> Fake {
    let fake = Fake::new();
    fake.0.per_folder.store(false, Ordering::SeqCst);
    fake
}

#[test]
fn whole_folder_watching_places_one_watch_for_the_chosen_folder() {
    let h = Harness::new();
    h.write("a/b/c/f.txt", "f");
    let fake = whole_folder_fake();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("the first scan", || h.has("a/b/c/f.txt"));
    wait_for("the watch", || fake.is_watched(&h.root));
    assert_eq!(fake.watch_count(), 1);

    // Changes deep in the tree, in new folders too, need no more watches.
    h.write("a/b/c/new.txt", "n");
    fake.changed(&h.path("a/b/c/new.txt"));
    wait_for("create", || h.has("a/b/c/new.txt"));
    h.write("a/b/c/new.txt", "longer text");
    fake.changed(&h.path("a/b/c/new.txt"));
    wait_for("edit", || h.size_of("a/b/c/new.txt") == Some(11));
    fs::rename(h.path("a/b/c/new.txt"), h.path("a/b/moved.txt")).unwrap();
    fake.gone(&h.path("a/b/c/new.txt"));
    fake.changed(&h.path("a/b/moved.txt"));
    wait_for("rename", || {
        h.has("a/b/moved.txt") && !h.has("a/b/c/new.txt")
    });
    h.write("x/y/z/deep.txt", "d");
    fake.changed(&h.path("x"));
    wait_for("new folders", || h.has("x/y/z/deep.txt"));
    fs::remove_file(h.path("a/b/moved.txt")).unwrap();
    fake.gone(&h.path("a/b/moved.txt"));
    wait_for("delete", || !h.has("a/b/moved.txt"));
    assert_eq!(fake.watch_count(), 1);
    assert_eq!(fake.ops(), vec![Op::Watch(h.root.clone())]);
    assert_eq!(watcher.status().unwatched, 0);
    watcher.stop();
}

#[test]
fn a_gone_event_inside_does_not_remove_the_chosen_folders_watch() {
    let h = Harness::new();
    h.write("a/b/f.txt", "f");
    h.write("keep.txt", "k");
    let fake = whole_folder_fake();
    let watcher = h.start_fake(quick(), &fake);
    wait_for("the watch", || fake.is_watched(&h.root));
    fs::remove_dir_all(h.path("a")).unwrap();
    fake.gone(&h.path("a/b"));
    fake.gone(&h.path("a"));
    wait_for("rows removed", || !h.has("a/b/f.txt") && !h.has("a"));
    assert!(fake.is_watched(&h.root));
    assert_eq!(fake.ops(), vec![Op::Watch(h.root.clone())]);
    watcher.stop();
}

#[test]
fn a_chosen_folder_that_goes_away_and_comes_back_is_watched_again() {
    let h = Harness::new();
    h.write("a/x.txt", "x");
    let fake = whole_folder_fake();
    let options = WatchOptions {
        retry_unavailable: Duration::from_millis(150),
        ..quick()
    };
    let watcher = h.start_fake(options, &fake);
    wait_for("the watch", || fake.is_watched(&h.root));
    let away = h.base.join("away");
    fs::rename(&h.root, &away).unwrap();
    watcher.rescan();
    wait_for("unavailable", || h.state() == FolderState::Unavailable);
    wait_for("the watch dropped", || fake.watch_count() == 0);

    fs::rename(&away, &h.root).unwrap();
    h.write("a/back.txt", "b");
    wait_for("ready again", || h.state() == FolderState::Ready);
    wait_for("the new file", || h.has("a/back.txt"));
    wait_for("watched again", || fake.is_watched(&h.root));
    assert_eq!(fake.watch_count(), 1);
    watcher.stop();
}
