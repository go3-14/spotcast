//! The check after an unclean end and the repair of a damaged database, and what a full
//! disk does to the queue.

mod queue_common;

use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use queue_common::{FakeClock, FakePower, FnHandler, START};
use rusqlite::Connection;
use spotcast_core::check::{self, Health};
use spotcast_core::queue::{JobHandler, Step};
use spotcast_core::{Database, Error, JobKind, Queue, folders, settings, usage};

struct World {
    dir: tempfile::TempDir,
    docs: PathBuf,
}

impl World {
    /// A closed database with a chosen folder, a folder that cannot be seen now, settings,
    /// usage, and enough text to fill many pages.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let mut world = World { dir, docs };
        let db = Database::open(&world.path()).unwrap();
        let folder = db.write(|tx| folders::add(tx, &world.docs)).unwrap();
        // As it is stored, which is how it must come back.
        world.docs = PathBuf::from(&folder.path);
        db.write(|tx| {
            tx.execute("UPDATE folders SET read_images = 1", [])?;
            tx.execute(
                "INSERT INTO folders (path, added_at) VALUES (?1, 0)",
                [world.unplugged()],
            )?;
            settings::set(tx, "photos", "0")?;
            settings::set(tx, "battery", "nonsense")?;
            let excluded = world.docs.join("skip");
            settings::set(tx, &format!("excluded:{}", excluded.display()), "1")?;
            settings::set(tx, "excluded:/outside/every/folder", "1")?;
            usage::record(tx, usage::Kind::App, "editor", 1000)?;
            for i in 0..200 {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (?1, ?2, ?2, 'text', 1, 1)",
                    (folder.id, format!("{}/{i}.txt", world.docs.display())),
                )?;
                tx.execute(
                    "INSERT INTO sections (file_id, ord, text) VALUES (?1, 0, ?2)",
                    (tx.last_insert_rowid(), format!("harbour {i} ").repeat(200)),
                )?;
            }
            Ok(())
        })
        .unwrap();
        drop(db);
        world
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("spotcast.db")
    }

    fn unplugged(&self) -> String {
        // Next to `docs` as it is stored, so that both sort the same way everywhere. The
        // temporary folder can have a short name on Windows, such as RUNNER~1.
        let beside = self.docs.with_file_name("unplugged");
        beside.display().to_string()
    }

    fn root_page(&self, name: &str) -> u64 {
        Connection::open(self.path())
            .unwrap()
            .query_row(
                "SELECT rootpage FROM sqlite_schema WHERE name = ?1",
                [name],
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as u64
    }

    /// Writes rubbish over one page, numbered from 1.
    fn spoil(&self, page: u64) {
        overwrite(&self.path(), (page - 1) * 4096, &[0x5a; 4096]);
    }

    /// What the user chose: folders, settings and usage, as far as they are there.
    fn choices(&self, db: &Database) -> (Vec<(String, bool)>, Vec<String>, usize) {
        let conn = db.reader().unwrap();
        let chosen = folders::list(&conn)
            .unwrap()
            .into_iter()
            .map(|f| (f.path, f.read_images))
            .collect();
        let mut stmt = conn
            .prepare("SELECT key FROM settings ORDER BY key")
            .unwrap();
        let keys = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let used = usage::load(&conn, usage::Kind::App).unwrap().len();
        (chosen, keys, used)
    }

    fn kept(&self) -> (Vec<(String, bool)>, Vec<String>, usize) {
        (
            vec![
                (self.docs.display().to_string(), true),
                (self.unplugged(), false),
            ],
            vec![
                format!("excluded:{}", self.docs.join("skip").display()),
                "photos".to_string(),
            ],
            1,
        )
    }
}

fn overwrite(path: &Path, at: u64, bytes: &[u8]) {
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(at)).unwrap();
    file.write_all(bytes).unwrap();
}

fn sections(db: &Database) -> i64 {
    db.reader()
        .unwrap()
        .query_row("SELECT count(*) FROM sections", [], |r| r.get(0))
        .unwrap()
}

/// Takes one section out of the keyword index, so it no longer matches the text.
fn spoil_keyword_index(path: &Path) {
    Connection::open(path)
        .unwrap()
        .execute(
            "INSERT INTO sections_fts(sections_fts, rowid, text) \
             SELECT 'delete', id, text FROM sections WHERE id = 7",
            [],
        )
        .unwrap();
}

#[test]
fn a_sound_database_is_left_as_it_is() {
    let world = World::new();
    let opened = check::open(&world.path(), true).unwrap();
    assert!(!opened.rebuilt);
    assert_eq!(check::check(&opened.db).unwrap(), Health::Sound);
    assert_eq!(sections(&opened.db), 200);
}

#[test]
fn a_wrong_keyword_index_alone_is_built_again_and_only_after_an_unclean_end() {
    let world = World::new();
    spoil_keyword_index(&world.path());

    let clean = check::open(&world.path(), false).unwrap();
    assert_eq!(check::check(&clean.db).unwrap(), Health::KeywordIndex);
    drop(clean);

    let opened = check::open(&world.path(), true).unwrap();
    assert!(!opened.rebuilt, "the index itself was kept");
    assert_eq!(check::check(&opened.db).unwrap(), Health::Sound);
    assert_eq!(sections(&opened.db), 200);
}

#[test]
fn a_damaged_database_is_made_again_with_what_the_user_chose() {
    let world = World::new();
    world.spoil(world.root_page("sections"));
    let opened = check::open(&world.path(), true).unwrap();
    assert!(opened.rebuilt);
    assert_eq!(sections(&opened.db), 0);
    assert_eq!(world.choices(&opened.db), world.kept());
    assert!(world.dir.path().join("spotcast-damaged.db").exists());
    assert!(!world.dir.path().join("spotcast-rebuilt.db").exists());
    assert!(!world.dir.path().join("spotcast-new.db").exists());
}

#[test]
fn a_table_that_cannot_be_read_does_not_lose_the_others() {
    for table in ["folders", "settings", "usage"] {
        let world = World::new();
        world.spoil(world.root_page(table));
        let db = check::open(&world.path(), true).unwrap().db;
        let (chosen, keys, used) = world.choices(&db);
        let (all_chosen, all_keys, all_used) = world.kept();
        match table {
            // The paths are read from their own index, so only the switch is lost.
            "folders" => {
                let paths: Vec<(String, bool)> = all_chosen
                    .into_iter()
                    .map(|(path, _)| (path, false))
                    .collect();
                assert_eq!((chosen, keys, used), (paths, all_keys, all_used));
            }
            "settings" => assert_eq!((chosen, keys, used), (all_chosen, vec![], all_used)),
            _ => assert_eq!((chosen, keys, used), (all_chosen, all_keys, 0)),
        }
    }
}

#[test]
fn when_nothing_can_be_read_the_user_is_told_that_the_folders_are_lost() {
    let world = World::new();
    // Everything on the first page after the file header: the list of the tables.
    overwrite(&world.path(), 100, &[0x5a; 3996]);
    let opened = check::open(&world.path(), true).unwrap();
    assert!(opened.rebuilt && opened.folders_lost);
    assert!(world.choices(&opened.db).0.is_empty());

    let other = World::new();
    other.spoil(other.root_page("sections"));
    let opened = check::open(&other.path(), true).unwrap();
    assert!(opened.rebuilt && !opened.folders_lost);
}

#[test]
fn a_repair_stopped_between_its_steps_is_finished_at_the_next_start() {
    // After the new database is complete, the old one moves file by file.
    for moved in [false, true] {
        let world = World::new();
        let ready = World::new();
        let rebuilt = world.dir.path().join("spotcast-rebuilt.db");
        fs::copy(ready.path(), &rebuilt).unwrap();
        world.spoil(world.root_page("sections"));
        if moved {
            fs::rename(world.path(), world.dir.path().join("spotcast-damaged.db")).unwrap();
        }
        let opened = check::open(&world.path(), true).unwrap();
        assert!(opened.rebuilt);
        assert_eq!(sections(&opened.db), 200);
        assert!(!rebuilt.exists());
        assert!(world.dir.path().join("spotcast-damaged.db").exists());
    }
    // Before that, what was half built is thrown away.
    let world = World::new();
    fs::write(world.dir.path().join("spotcast-new.db"), b"half").unwrap();
    world.spoil(world.root_page("sections"));
    let opened = check::open(&world.path(), true).unwrap();
    assert_eq!(world.choices(&opened.db), world.kept());
}

#[test]
fn a_newer_database_and_a_file_with_no_first_page_stay_untouched() {
    let newer = World::new();
    Connection::open(newer.path())
        .unwrap()
        .pragma_update(None, "user_version", 999)
        .unwrap();
    newer.spoil(newer.root_page("sections"));
    let foreign = World::new();
    foreign.spoil(1);
    for (world, wanted_newer) in [(newer, true), (foreign, false)] {
        let before = fs::read(world.path()).unwrap();
        match check::open(&world.path(), true) {
            Err(Error::NewerDatabase { .. }) => assert!(wanted_newer),
            Err(Error::NotSpotcast) => assert!(!wanted_newer),
            other => panic!("not refused: {:?}", other.map(|o| o.rebuilt)),
        }
        assert_eq!(fs::read(world.path()).unwrap(), before);
        assert!(!world.dir.path().join("spotcast-damaged.db").exists());
    }
}

#[cfg(unix)]
#[test]
fn a_database_without_permission_is_not_taken_for_damaged() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new();
    fs::set_permissions(world.path(), fs::Permissions::from_mode(0o000)).unwrap();
    // Nothing to see when the tests run as root.
    if fs::read(world.path()).is_err() {
        assert!(check::open(&world.path(), true).is_err());
        assert!(!world.dir.path().join("spotcast-damaged.db").exists());
    }
    fs::set_permissions(world.path(), fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_full_disk_fails_no_job_and_work_goes_on_when_there_is_room() {
    let world = World::new();
    let db = Arc::new(Database::open(&world.path()).unwrap());
    db.write(|tx| {
        tx.execute_batch("CREATE TABLE results (body BLOB)")?;
        for id in 1..=8 {
            spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0)?;
        }
        let pages: i64 = tx.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        tx.query_row(&format!("PRAGMA max_page_count = {pages}"), [], |_| Ok(()))?;
        Ok(())
    })
    .unwrap();
    // Half of the jobs write in their save, the others on their own, as embed jobs do.
    let own = db.clone();
    let handler = FnHandler::new(JobKind::Text, 1, move |jobs| {
        jobs.iter()
            .map(|job| {
                let big = "INSERT INTO results VALUES (zeroblob(1000000))";
                if job.file.id % 2 == 0 {
                    own.write(|tx| Ok(tx.execute(big, [])?)).map_err(|_| {
                        spotcast_core::JobError::Temporary("could not be saved".into())
                    })?;
                }
                let save: spotcast_core::SaveFn = Box::new(move |tx| {
                    tx.execute(big, [])?;
                    Ok(())
                });
                Ok(save)
            })
            .collect()
    });
    let clock = Arc::new(FakeClock(AtomicI64::new(START)));
    let queue = Queue::new(
        db.clone(),
        vec![handler as Arc<dyn JobHandler>],
        Arc::new(FakePower(AtomicBool::new(false))),
        clock.clone(),
    )
    .unwrap();
    let jobs = |sql: &str| -> i64 {
        db.reader()
            .unwrap()
            .query_row(&format!("SELECT count(*) FROM jobs {sql}"), [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    // Far more tries than a job has attempts.
    for _ in 0..8 {
        while matches!(queue.run_once().unwrap(), Step::Ran { .. }) {}
        clock.0.fetch_add(1000, Ordering::SeqCst);
    }
    assert_eq!(jobs(""), 8);
    assert_eq!(jobs("WHERE state = 'queued' AND attempts = 0"), 8);
    assert!(queue.status().unwrap().disk_full);

    db.write(|tx| {
        tx.query_row("PRAGMA max_page_count = 100000", [], |_| Ok(()))?;
        Ok(())
    })
    .unwrap();
    while matches!(queue.run_once().unwrap(), Step::Ran { .. }) {}
    assert_eq!(jobs(""), 0);
    assert!(!queue.status().unwrap().disk_full);
}

/// Not a test of anything: prints how long the check after an unclean end takes. Run it in a
/// release build with `--ignored --nocapture`; `SPOTCAST_CHECK_MB` sets the size.
#[test]
#[ignore = "a measurement, which needs about a gigabyte of disk"]
fn time_the_check_of_a_large_database() {
    let wanted: u64 = std::env::var("SPOTCAST_CHECK_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("spotcast.db");
    let db = Database::open(&path).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
        Ok(())
    })
    .unwrap();
    let mut files = 0u64;
    let mut state = 1u64;
    while fs::metadata(&path).unwrap().len() < wanted * 1_000_000 {
        db.write(|tx| {
            for _ in 0..2000 {
                files += 1;
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (1, ?1, ?1, 'text', 1, 1)",
                    [format!("/f/{files}.txt")],
                )?;
                let file = tx.last_insert_rowid();
                // About 3 KB of words from a vocabulary of 50,000.
                let text: String = (0..400)
                    .map(|_| {
                        state = state
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1);
                        format!("w{} ", (state >> 33) % 50_000)
                    })
                    .collect();
                tx.execute(
                    "INSERT INTO sections (file_id, ord, text) VALUES (?1, 0, ?2)",
                    (file, text),
                )?;
                tx.execute(
                    "INSERT INTO passages (section_id, ord, start_byte, end_byte) \
                     VALUES (?1, 0, 0, 1)",
                    [tx.last_insert_rowid()],
                )?;
                tx.execute(
                    "INSERT INTO passage_vectors (passage_id, model, scale, vector) \
                     VALUES (?1, 'm', 1, randomblob(384))",
                    [tx.last_insert_rowid()],
                )?;
                tx.execute(
                    "INSERT INTO thumbnails (file_id, jpeg) VALUES (?1, randomblob(5000))",
                    [file],
                )?;
            }
            Ok(())
        })
        .unwrap();
    }
    drop(db);
    let size = fs::metadata(&path).unwrap().len() / 1_000_000;
    for unclean in [false, true, true] {
        let started = std::time::Instant::now();
        let opened = check::open(&path, unclean).unwrap();
        eprintln!(
            "{size} MB, {files} files, unclean {unclean}: {:.2?}",
            started.elapsed()
        );
        assert!(!opened.rebuilt);
    }
}
