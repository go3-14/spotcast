//! The scanner and photos: a file's data follows its name and content.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

use spotcast_core::image_text;
use spotcast_core::photos::{self, PhotoData};
use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::text::document_sections;
use spotcast_core::vectors::Quantized;
use spotcast_core::{Database, Folder, folders};

const MODEL: &str = "test-model";
/// Sub-second part of a time, so that a rename is seen as a move.
const FRACTION: u32 = 123_456_789;

struct Harness {
    _dir: tempfile::TempDir,
    root: PathBuf,
    folder: Folder,
    db: Arc<Database>,
    scanner: Scanner,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("photos-")
            .tempdir()
            .unwrap();
        let base = plain_path(fs::canonicalize(dir.path()).unwrap());
        let root = base.join("root");
        fs::create_dir_all(&root).unwrap();
        let db = Arc::new(Database::open(&base.join("spotcast.db")).unwrap());
        let folder = db.write(|tx| folders::add(tx, &root)).unwrap();
        let scanner = Scanner::new(db.clone(), Arc::new(()));
        Self {
            _dir: dir,
            root,
            folder,
            db,
            scanner,
        }
    }

    fn scan(&self) {
        let cancel = AtomicBool::new(false);
        self.scanner
            .scan_folder(&self.folder, &ScanOptions::default(), &cancel)
            .unwrap();
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn id(&self, name: &str) -> i64 {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT id FROM files WHERE path = ?1",
                [native(&self.path(name))],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db
            .reader()
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    /// The (kind, priority, generation) of each job of a file.
    fn jobs(&self, name: &str) -> Vec<(String, i64, i64)> {
        let id = self.id(name);
        let conn = self.db.reader().unwrap();
        let mut stmt = conn
            .prepare("SELECT kind, priority, generation FROM jobs WHERE file_id = ?1 ORDER BY kind")
            .unwrap();
        stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn has_job(&self, name: &str, kind: &str) -> bool {
        self.jobs(name).iter().any(|(k, _, _)| k == kind)
    }

    fn generation(&self, name: &str, kind: &str) -> i64 {
        self.jobs(name)
            .iter()
            .find(|(k, _, _)| k == kind)
            .map_or(-1, |j| j.2)
    }

    fn content_hash(&self, name: &str) -> Option<Vec<u8>> {
        self.db
            .reader()
            .unwrap()
            .query_row(
                "SELECT content_hash FROM files WHERE id = ?1",
                [self.id(name)],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Gives a file photo data, as the photo job would.
    fn give_photo_data(&self, name: &str, hash: &[u8]) {
        let id = self.id(name);
        let data = PhotoData {
            width: 300,
            height: 200,
            hash: hash.to_vec(),
            thumbnail: Some(vec![9, 9]),
            vector: Quantized::from_unit(&[0.6, 0.8]),
        };
        self.db
            .write(|tx| photos::save(tx, id, MODEL, &data))
            .unwrap();
    }

    fn add_section(&self, name: &str) {
        let id = self.id(name);
        self.db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO sections (file_id, ord, text) VALUES (?1, 0, 'words')",
                    [id],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn image_rows(&self, name: &str) -> i64 {
        self.count(&format!(
            "SELECT (SELECT count(*) FROM images WHERE file_id = {0}) \
             + (SELECT count(*) FROM image_vectors WHERE file_id = {0}) \
             + (SELECT count(*) FROM thumbnails WHERE file_id = {0})",
            self.id(name)
        ))
    }

    /// Switches text in this folder's pictures on or off, as the engine does.
    fn read_images(&self, on: bool) {
        let id = self.folder.id;
        self.db
            .write(|tx| image_text::set_folder(tx, id, on, "test-reader"))
            .unwrap();
    }

    /// Stores text read from a picture, as the image text job does.
    fn picture_text(&self, name: &str, text: &str) {
        let id = self.id(name);
        let sections = document_sections(None, None, text);
        self.db
            .write(|tx| image_text::store(tx, id, "test-reader", &[1], &sections))
            .unwrap();
    }

    fn finish_picture_job(&self, name: &str) {
        let id = self.id(name);
        self.db
            .write(|tx| {
                tx.execute(
                    "DELETE FROM jobs WHERE file_id = ?1 AND kind = 'image_text'",
                    [id],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn image_text_row(&self, name: &str) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM image_text WHERE file_id = {}",
            self.id(name)
        ))
    }

    fn section_rows(&self, name: &str) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM sections WHERE file_id = {}",
            self.id(name)
        ))
    }
}

fn plain_path(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy().into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => path,
    }
}

/// The path as the database stores it, with the system's separator.
fn native(path: &Path) -> String {
    path.components()
        .collect::<PathBuf>()
        .to_str()
        .unwrap()
        .to_string()
}

fn write(path: &Path, contents: &[u8]) {
    fs::write(path, contents).unwrap();
}

fn stamp(path: &Path, nanos: u32) {
    let time = UNIX_EPOCH + Duration::new(1_700_000_000, nanos);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

#[test]
fn new_photos_get_a_low_priority_image_job_and_text_is_not_touched() {
    let h = Harness::new();
    write(&h.path("a.jpg"), b"not really a jpeg");
    write(&h.path("icon.svg"), b"<svg/>");
    h.scan();
    assert_eq!(h.jobs("a.jpg"), vec![("image".into(), -1, 1)]);
    assert!(h.jobs("icon.svg").is_empty());
}

#[test]
fn image_renamed_to_text_loses_its_photo_data_and_gets_a_text_job() {
    let h = Harness::new();
    write(&h.path("pic.jpg"), b"pixels");
    stamp(&h.path("pic.jpg"), FRACTION);
    h.scan();
    h.give_photo_data("pic.jpg", &[1, 2]);
    fs::rename(h.path("pic.jpg"), h.path("pic.txt")).unwrap();
    h.scan();
    assert_eq!(h.image_rows("pic.txt"), 0);
    assert_eq!(h.content_hash("pic.txt"), None);
    assert!(!h.has_job("pic.txt", "image"));
    assert!(h.has_job("pic.txt", "text"));
}

#[test]
fn text_renamed_to_image_loses_its_sections_and_gets_an_image_job() {
    let h = Harness::new();
    write(&h.path("note.txt"), b"hello");
    stamp(&h.path("note.txt"), FRACTION);
    h.scan();
    h.add_section("note.txt");
    assert!(h.content_hash("note.txt").is_none());
    fs::rename(h.path("note.txt"), h.path("note.png")).unwrap();
    h.scan();
    assert_eq!(h.section_rows("note.png"), 0);
    assert!(!h.has_job("note.png", "text"));
    assert!(h.has_job("note.png", "image"));
}

#[test]
fn image_renamed_to_a_secret_name_loses_everything() {
    let h = Harness::new();
    write(&h.path("pic.png"), b"pixels");
    stamp(&h.path("pic.png"), FRACTION);
    h.scan();
    h.give_photo_data("pic.png", &[3]);
    fs::rename(h.path("pic.png"), h.path("id_rsa.png")).unwrap();
    h.scan();
    assert_eq!(h.image_rows("id_rsa.png"), 0);
    assert_eq!(h.content_hash("id_rsa.png"), None);
    assert!(h.jobs("id_rsa.png").is_empty());
}

#[test]
fn image_renamed_to_another_image_keeps_its_data_and_is_not_queued_again() {
    let h = Harness::new();
    write(&h.path("pic.jpg"), b"pixels");
    stamp(&h.path("pic.jpg"), FRACTION);
    h.scan();
    h.give_photo_data("pic.jpg", &[4]);
    let generation = h.generation("pic.jpg", "image");
    fs::rename(h.path("pic.jpg"), h.path("pic.webp")).unwrap();
    h.scan();
    assert_eq!(h.image_rows("pic.webp"), 3);
    assert_eq!(h.content_hash("pic.webp"), Some(vec![4]));
    assert_eq!(h.generation("pic.webp", "image"), generation);
}

#[test]
fn a_touched_photo_keeps_its_hash_so_it_is_not_processed_again() {
    let h = Harness::new();
    write(&h.path("pic.jpg"), b"pixels");
    h.scan();
    h.give_photo_data("pic.jpg", &[5]);
    // Same contents, new modified time: a change for the scanner.
    stamp(&h.path("pic.jpg"), FRACTION);
    h.scan();
    assert_eq!(h.content_hash("pic.jpg"), Some(vec![5]));
    assert_eq!(h.image_rows("pic.jpg"), 3);
    assert!(
        h.has_job("pic.jpg", "image"),
        "the job is queued for the hash check"
    );
}

#[test]
fn a_changed_text_file_keeps_its_hash_when_it_is_still_text() {
    let h = Harness::new();
    write(&h.path("notes.txt"), b"hello");
    h.scan();
    h.db.write(|tx| {
        tx.execute(
            "UPDATE files SET content_hash = X'07' WHERE name = 'notes.txt'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    write(&h.path("notes.txt"), b"hello again");
    h.scan();
    assert_eq!(h.content_hash("notes.txt"), Some(vec![7]));
}

#[test]
fn a_changed_file_that_is_neither_text_nor_photo_loses_its_hash() {
    let h = Harness::new();
    write(&h.path("notes.txt"), b"hello");
    h.scan();
    h.db.write(|tx| {
        tx.execute(
            "UPDATE files SET content_hash = X'07' WHERE name = 'notes.txt'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    // Too big to be text now, and no photo: the hash of the old text goes.
    write(&h.path("notes.txt"), &vec![b'a'; 2 * 1024 * 1024 + 1]);
    h.scan();
    assert_eq!(h.content_hash("notes.txt"), None);
}

#[test]
fn image_renamed_to_another_picture_format_loses_its_image_job() {
    let h = Harness::new();
    write(&h.path("a.gif"), b"gif");
    h.scan();
    assert!(h.has_job("a.gif", "image"));
    fs::rename(h.path("a.gif"), h.path("a.tif")).unwrap();
    h.scan();
    assert!(h.jobs("a.tif").is_empty());
}

#[test]
fn a_touched_picture_keeps_its_text_until_the_job_decides() {
    let h = Harness::new();
    write(&h.path("pic.jpg"), b"pixels");
    h.scan();
    h.read_images(true);
    h.picture_text("pic.jpg", "quarterly report");
    // Same contents, new modified time: the picture text must survive the scan.
    stamp(&h.path("pic.jpg"), FRACTION);
    h.scan();
    assert_eq!(h.section_rows("pic.jpg"), 1);
    assert_eq!(h.image_text_row("pic.jpg"), 1);
    assert!(h.has_job("pic.jpg", "image_text"));
}

#[test]
fn an_edited_picture_keeps_its_text_until_the_job_replaces_it() {
    let h = Harness::new();
    write(&h.path("pic.jpg"), b"pixels");
    h.scan();
    h.read_images(true);
    h.picture_text("pic.jpg", "quarterly report");
    write(&h.path("pic.jpg"), b"other pixels");
    stamp(&h.path("pic.jpg"), FRACTION + 1);
    h.scan();
    assert_eq!(h.section_rows("pic.jpg"), 1);
    assert_eq!(h.image_text_row("pic.jpg"), 1);
    assert!(h.has_job("pic.jpg", "image_text"));
}

#[test]
fn a_new_picture_is_queued_only_where_text_in_pictures_is_on() {
    let h = Harness::new();
    write(&h.path("off.jpg"), b"pixels");
    h.scan();
    assert!(!h.has_job("off.jpg", "image_text"));
    h.read_images(true);
    write(&h.path("on.jpg"), b"pixels");
    h.scan();
    assert!(h.has_job("on.jpg", "image_text"));
    let priority = h
        .jobs("on.jpg")
        .iter()
        .find(|j| j.0 == "image_text")
        .map(|j| j.1);
    assert_eq!(priority, Some(-3));
}

#[test]
fn picture_renamed_to_a_text_name_loses_its_picture_text() {
    let h = Harness::new();
    write(&h.path("pic.png"), b"pixels");
    stamp(&h.path("pic.png"), FRACTION);
    h.scan();
    h.read_images(true);
    h.picture_text("pic.png", "quarterly report");
    fs::rename(h.path("pic.png"), h.path("pic.txt")).unwrap();
    h.scan();
    assert_eq!(h.section_rows("pic.txt"), 0);
    assert_eq!(h.image_text_row("pic.txt"), 0);
    assert!(!h.has_job("pic.txt", "image_text"));
}

#[test]
fn picture_renamed_to_another_picture_keeps_its_text_and_is_not_read_again() {
    let h = Harness::new();
    write(&h.path("pic.jpg"), b"pixels");
    stamp(&h.path("pic.jpg"), FRACTION);
    h.scan();
    h.read_images(true);
    h.picture_text("pic.jpg", "quarterly report");
    // The job queued when the folder was switched on has run, as the engine would do.
    h.finish_picture_job("pic.jpg");
    fs::rename(h.path("pic.jpg"), h.path("pic.webp")).unwrap();
    h.scan();
    assert_eq!(h.section_rows("pic.webp"), 1);
    assert_eq!(h.image_text_row("pic.webp"), 1);
    assert!(!h.has_job("pic.webp", "image_text"));
}

#[test]
fn text_renamed_to_a_picture_gets_its_picture_job_only_when_on() {
    let h = Harness::new();
    write(&h.path("note.txt"), b"hello");
    stamp(&h.path("note.txt"), FRACTION);
    h.scan();
    h.read_images(true);
    fs::rename(h.path("note.txt"), h.path("note.png")).unwrap();
    h.scan();
    assert!(h.has_job("note.png", "image_text"));
    assert_eq!(h.section_rows("note.png"), 0);
}
