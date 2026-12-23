//! Damages real databases and checks that the engine starts and ends with the same index as
//! before, or refuses with a clear message. `SPOTCAST_DAMAGE_SEED` repeats a run and
//! `SPOTCAST_DAMAGE_ROUNDS` sets how many damaged copies each test makes.
#![cfg(unix)]

mod common;
mod crash_common;

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crash_common::dump::{assert_same, assert_sound, dump};
use crash_common::engine::{Data, choose_folder, index_all};
use crash_common::tree::Tree;
use crash_common::{Rng, env_number};
use rusqlite::Connection;
use spotcast_proto::{Body, ReplyBody};

const PAGE: u64 = 4096;
const REBUILT: &str = "The index was damaged and is being rebuilt.";
const DAMAGED: &str = "The index is damaged. Restart Spotcast to rebuild it.";

#[test]
fn helper_process() {
    crash_common::engine::run_if_helper();
}

impl Data {
    fn has_damaged_copy(&self) -> bool {
        ["", "-wal", "-shm"]
            .iter()
            .any(|end| self.dir.join(format!("spotcast-damaged.db{end}")).exists())
    }
}

/// An indexed tree, and the database an engine left behind when it stopped.
struct Indexed {
    _dir: tempfile::TempDir,
    root: PathBuf,
    docs: PathBuf,
    database: PathBuf,
    expected: Vec<String>,
}

impl Indexed {
    fn new(seed: u64) -> Indexed {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let docs = root.join("docs");
        Tree::create(&docs, &mut Rng(seed), 70, false);
        let data = Data {
            dir: root.join("original"),
            delay_ms: 0,
        };
        let mut helper = data.spawn();
        let mut client = helper.client(&data.socket()).expect("the engine ended");
        choose_folder(&mut client, &docs);
        index_all(&data, &mut client, &docs);
        helper.stop();
        Indexed {
            expected: dump(&data.db()),
            database: data.db(),
            _dir: dir,
            root,
            docs,
        }
    }

    /// A data folder with a copy of the database, as after an unclean end.
    fn copy(&self, name: &str) -> Data {
        let data = Data {
            dir: self.root.join(name),
            delay_ms: 0,
        };
        fs::create_dir_all(&data.dir).unwrap();
        fs::copy(&self.database, data.db()).unwrap();
        fs::write(data.dir.join("engine.running"), "").unwrap();
        data
    }

    /// Pages that hold the chosen folders, or the list of tables. Damage there is tested in
    /// the core, because the choice of folders cannot be got back from anywhere else.
    fn folder_pages(&self) -> HashSet<u64> {
        let conn = Connection::open(&self.database).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT rootpage FROM sqlite_schema WHERE tbl_name = 'folders' AND rootpage > 0",
            )
            .unwrap();
        let mut pages: HashSet<u64> = stmt
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .map(|p| p.unwrap() as u64)
            .collect();
        schema_pages(&fs::read(&self.database).unwrap(), 1, &mut pages);
        pages
    }

    fn pages(&self) -> u64 {
        fs::metadata(&self.database).unwrap().len() / PAGE
    }

    /// Starts on the damaged copy, lets it finish, and compares.
    fn must_recover(&self, data: &Data, context: &str) {
        let mut helper = data.spawn();
        let mut client = helper.client(&data.socket()).unwrap_or_else(|| {
            panic!(
                "{context}: the engine did not start:\n{}",
                fs::read_to_string(data.log()).unwrap_or_default()
            )
        });
        index_all(data, &mut client, &self.docs);
        assert!(!client.search("harbour").is_empty(), "{context}");
        helper.stop();
        data.assert_no_panic();
        // The damaged file holds the text of the user's files, so it does not stay.
        assert!(!data.has_damaged_copy(), "{context}");
        assert_sound(&data.db());
        assert_same(&dump(&data.db()), &self.expected, context);
    }
}

/// The pages of the b-tree that lists the tables, whose root is page 1.
fn schema_pages(file: &[u8], page: u64, out: &mut HashSet<u64>) {
    out.insert(page);
    let start = ((page - 1) * PAGE) as usize;
    // Page 1 begins with the file header.
    let header = start + if page == 1 { 100 } else { 0 };
    // 5 marks an inner page of a table.
    if file[header] != 5 {
        return;
    }
    let number = |at: usize, len: usize| {
        file[at..at + len]
            .iter()
            .fold(0u64, |n, &b| (n << 8) | u64::from(b))
    };
    let cells = number(header + 3, 2) as usize;
    for i in 0..cells {
        let cell = start + number(header + 12 + 2 * i, 2) as usize;
        schema_pages(file, number(cell, 4), out);
    }
    schema_pages(file, number(header + 8, 4), out);
}

fn overwrite(path: &Path, at: u64, bytes: &[u8]) {
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(at)).unwrap();
    file.write_all(bytes).unwrap();
}

fn settings() -> (u64, u64) {
    (
        env_number("SPOTCAST_DAMAGE_SEED").unwrap_or(1),
        env_number("SPOTCAST_DAMAGE_ROUNDS").unwrap_or(4),
    )
}

#[test]
fn pages_overwritten_at_random_are_repaired() {
    let (seed, rounds) = settings();
    let indexed = Indexed::new(seed);
    let rng = &mut Rng(seed);
    let spared = indexed.folder_pages();
    for round in 0..rounds {
        let data = indexed.copy(&format!("pages{round}"));
        let mut hit = Vec::new();
        for _ in 0..1 + rng.below(6) {
            let page = 2 + rng.below(indexed.pages() - 1);
            if spared.contains(&page) {
                continue;
            }
            let fill: Vec<u8> = match rng.below(3) {
                0 => vec![0; PAGE as usize],
                _ => (0..PAGE).map(|_| rng.next() as u8).collect(),
            };
            overwrite(&data.db(), (page - 1) * PAGE, &fill);
            hit.push(page);
        }
        indexed.must_recover(&data, &format!("seed {seed}, round {round}, pages {hit:?}"));
    }
}

#[test]
fn cut_files_are_repaired_or_refused() {
    let (seed, rounds) = settings();
    let indexed = Indexed::new(seed);
    let rng = &mut Rng(seed ^ 0xC07);
    // Enough is left for the folders and the list of tables.
    let least = indexed.folder_pages().into_iter().max().unwrap() + 1;
    for round in 0..rounds.div_ceil(2) {
        let data = indexed.copy(&format!("cut{round}"));
        let length = least * PAGE + rng.below((indexed.pages() - least) * PAGE);
        OpenOptions::new()
            .write(true)
            .open(data.db())
            .unwrap()
            .set_len(length)
            .unwrap();
        indexed.must_recover(
            &data,
            &format!("seed {seed}, round {round}, cut to {length}"),
        );
    }
}

#[test]
fn a_deleted_write_ahead_log_is_survived() {
    let (seed, rounds) = settings();
    let indexed = Indexed::new(seed);
    let rng = &mut Rng(seed ^ 0x3A1);
    for round in 0..rounds.div_ceil(3) {
        let data = indexed.copy(&format!("wal{round}"));
        fs::remove_file(data.dir.join("engine.running")).unwrap();
        // Indexes everything again, and is killed while that is in the log.
        Connection::open(data.db())
            .unwrap()
            .execute_batch("DELETE FROM files WHERE parent_id IS NULL")
            .unwrap();
        let slow = Data {
            dir: data.dir.clone(),
            delay_ms: 3,
        };
        let mut helper = slow.spawn();
        helper.client(&slow.socket()).expect("the engine ended");
        std::thread::sleep(Duration::from_millis(rng.below(500)));
        helper.kill();
        let _ = fs::remove_file(data.dir.join("spotcast.db-wal"));
        // Not to wait the ten seconds a job in work at the kill would. The database may
        // be too damaged for this, which is fine.
        if let Ok(conn) = Connection::open(data.db()) {
            let _ = conn.execute(
                "UPDATE jobs SET state = 'queued' WHERE state = 'running'",
                [],
            );
        }
        indexed.must_recover(&data, &format!("seed {seed}, round {round}, no log"));
    }
}

#[test]
fn a_repair_killed_at_random_points_loses_nothing() {
    let (seed, rounds) = settings();
    let indexed = Indexed::new(seed);
    let rng = &mut Rng(seed ^ 0x9A1);
    for round in 0..rounds.div_ceil(3) {
        let data = indexed.copy(&format!("kill{round}"));
        for page in indexed.pages() / 2..indexed.pages() / 2 + 3 {
            overwrite(&data.db(), page * PAGE, &[0x5a; PAGE as usize]);
        }
        for _ in 0..8 {
            let mut helper = data.spawn();
            std::thread::sleep(Duration::from_millis(rng.below(60)));
            helper.kill();
        }
        indexed.must_recover(&data, &format!("seed {seed}, round {round}, killed repair"));
    }
}

#[test]
fn a_file_with_a_destroyed_first_page_is_refused_and_left_alone() {
    let indexed = Indexed::new(1);
    let data = indexed.copy("first");
    overwrite(&data.db(), 0, &[0x5a; 100]);
    let before = fs::read(data.db()).unwrap();
    let mut helper = data.spawn();
    assert!(!helper.wait_exit());
    let log = fs::read_to_string(data.log()).unwrap();
    assert!(
        log.contains("spotcast.db is not a Spotcast database")
            && log.contains("Move it away and start Spotcast again"),
        "{log}"
    );
    assert_eq!(fs::read(data.db()).unwrap(), before);
}

fn problems(client: &mut common::Client) -> Vec<String> {
    client.status().problems
}

#[test]
fn damage_met_while_running_is_said_and_repaired_at_the_next_start() {
    let indexed = Indexed::new(1);
    let data = indexed.copy("running");
    fs::remove_file(data.dir.join("engine.running")).unwrap();
    // The keyword index is not read at start, so only a search finds this.
    Connection::open(data.db())
        .unwrap()
        .execute(
            "UPDATE sections_fts_data SET block = zeroblob(40) WHERE id > 10",
            [],
        )
        .unwrap();
    let mut helper = data.spawn();
    let mut client = helper.client(&data.socket()).expect("the engine ended");
    client.request(Body::Search {
        query: "harbour".into(),
        limit: 20,
        photos: false,
        apps: false,
    });
    assert!(problems(&mut client).contains(&DAMAGED.to_string()));
    helper.stop();
    assert!(
        data.dir.join("engine.running").exists(),
        "the next start must check"
    );

    let mut helper = data.spawn();
    let mut client = helper.client(&data.socket()).expect("the engine ended");
    index_all(&data, &mut client, &indexed.docs);
    assert!(!problems(&mut client).contains(&DAMAGED.to_string()));
    assert!(!client.search("harbour").is_empty());
    // A keyword index alone is built again without making the database again.
    assert!(!problems(&mut client).contains(&REBUILT.to_string()));
    assert!(matches!(client.ok(Body::Status), ReplyBody::Status(_)));
    helper.stop();
    assert!(!data.dir.join("engine.running").exists());
    assert_sound(&data.db());
    assert_same(
        &dump(&data.db()),
        &indexed.expected,
        "after damage while running",
    );
}

#[test]
fn a_rebuilt_index_is_said_until_the_next_start() {
    let indexed = Indexed::new(1);
    let data = indexed.copy("said");
    overwrite(
        &data.db(),
        indexed.pages() / 2 * PAGE,
        &[0x5a; 3 * PAGE as usize],
    );
    let mut helper = data.spawn();
    let mut client = helper.client(&data.socket()).expect("the engine ended");
    assert!(problems(&mut client).contains(&REBUILT.to_string()));
    index_all(&data, &mut client, &indexed.docs);
    helper.stop();
    let mut helper = data.spawn();
    let mut client = helper.client(&data.socket()).expect("the engine ended");
    assert!(!problems(&mut client).contains(&REBUILT.to_string()));
    helper.stop();
}

#[test]
fn a_copy_left_by_a_stopped_repair_is_removed_at_start() {
    let indexed = Indexed::new(1);
    let data = indexed.copy("leftover");
    for name in ["spotcast-damaged.db", "spotcast-damaged.db-wal"] {
        fs::write(data.dir.join(name), "old text").unwrap();
    }
    indexed.must_recover(&data, "a copy left behind");
}

#[test]
fn the_damaged_file_is_kept_while_the_folders_are_lost() {
    let indexed = Indexed::new(1);
    let data = indexed.copy("lost");
    // The list of the tables, so that not even the folders can be read.
    overwrite(&data.db(), 100, &[0x5a; 3996]);
    let lost = |client: &mut common::Client| {
        problems(client)
            .iter()
            .any(|p| p.contains("spotcast-damaged.db"))
    };
    // Twice: the second start has no folders either.
    for _ in 0..2 {
        let mut helper = data.spawn();
        let mut client = helper.client(&data.socket()).expect("the engine ended");
        assert!(lost(&mut client));
        helper.stop();
        assert!(data.has_damaged_copy());
    }
    let mut helper = data.spawn();
    let mut client = helper.client(&data.socket()).expect("the engine ended");
    choose_folder(&mut client, &indexed.docs);
    index_all(&data, &mut client, &indexed.docs);
    helper.stop();
    let mut helper = data.spawn();
    let mut client = helper.client(&data.socket()).expect("the engine ended");
    assert!(!lost(&mut client));
    assert!(!data.has_damaged_copy());
    helper.stop();
}
