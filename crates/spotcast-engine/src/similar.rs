//! Photos that look like one photo. The photo's stored vector is the query, so no model
//! is loaded. See "Searching photos" in `docs/ENGINE.md`.

use std::path::Path;

use spotcast_core::vectors::Quantized;
use spotcast_core::{Database, FileEntry, FileKind, files, photos};
use spotcast_proto::error_code;

use crate::photo_index::{PhotoHit, PhotoIndex};
use crate::photos::MODEL_KEY;
use crate::requests::ApiError;
use crate::search::MAX_PHOTOS;

/// Photos below this score are left out. Picture-to-picture scores are on another scale
/// than text-to-picture ones. Chosen from 1,000 public photos (decision 13 in
/// `docs/DECISIONS.md`): resized and cropped copies score at least 0.88, and most photos
/// keep about a dozen others instead of always 24.
pub(crate) const MIN_SIMILAR_SCORE: f32 = 0.70;

/// The photos most like the one at `path`, best first, without that photo itself.
pub(crate) fn find(
    db: &Database,
    index: &PhotoIndex,
    path: &str,
    limit: usize,
) -> Result<Vec<PhotoHit>, ApiError> {
    // A reader of its own, so that a search on the same client cannot interrupt it.
    let conn = db.reader()?;
    let file = checked_photo(&conn, path)?;
    let row = photos::vector_of(&conn, MODEL_KEY, file.id)?.ok_or_else(not_indexed)?;
    let query = Quantized::from_bytes(row.scale, &row.bytes).restore();
    index.refresh(&conn)?;
    let count = limit.min(MAX_PHOTOS);
    Ok(index.search(
        &conn,
        &query,
        count,
        MIN_SIMILAR_SCORE,
        Some(file.id),
        None,
        &|| false,
    )?)
}

/// Finds the photo and checks, in order, that it is in a searched folder, that Spotcast
/// reads it as a photo, that it is indexed and that it is not an icon.
fn checked_photo(conn: &rusqlite::Connection, path: &str) -> Result<FileEntry, ApiError> {
    let file = find_file(conn, path)?.ok_or_else(|| {
        ApiError::new(
            error_code::NOT_FOUND,
            "that file is not in a folder that is searched",
        )
    })?;
    if file.kind != FileKind::Image || !photos::is_candidate(&file.name) {
        return Err(ApiError::new(
            error_code::INVALID,
            "that file is not a photo that Spotcast reads",
        ));
    }
    let (width, height) = photos::size_of(conn, file.id)?.ok_or_else(not_indexed)?;
    if width.max(height) < photos::MIN_SIDE {
        return Err(ApiError::new(
            error_code::INVALID,
            format!(
                "that photo is too small to compare; photos under {} pixels are skipped",
                photos::MIN_SIDE
            ),
        ));
    }
    Ok(file)
}

fn not_indexed() -> ApiError {
    ApiError::new(
        error_code::BUSY,
        "that photo has not been indexed yet; `spotcast status` says how many are left",
    )
}

/// The file at `path`. If that path is not stored, the path with links resolved is tried,
/// because stored paths have none.
fn find_file(conn: &rusqlite::Connection, path: &str) -> Result<Option<FileEntry>, ApiError> {
    if let Some(file) = files::by_path(conn, path)? {
        return Ok(Some(file));
    }
    let Ok(real) = Path::new(path).canonicalize() else {
        return Ok(None);
    };
    match real.to_str() {
        Some(text) => Ok(files::by_path(conn, text)?),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use spotcast_core::photos::PhotoData;
    use spotcast_core::vectors::Quantized;
    use spotcast_core::{folders, photos};

    const MODEL: &str = MODEL_KEY;

    struct Fixture {
        _dir: tempfile::TempDir,
        /// The searched folder, as the database stores it.
        root: PathBuf,
        db: Database,
        index: PhotoIndex,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("spotcast.db")).unwrap();
        db.write(|tx| folders::add(tx, dir.path()).map(|_| ()))
            .unwrap();
        let stored: String = db
            .reader()
            .unwrap()
            .query_row("SELECT path FROM folders", [], |r| r.get(0))
            .unwrap();
        Fixture {
            _dir: dir,
            root: PathBuf::from(stored),
            db,
            index: PhotoIndex::new(MODEL),
        }
    }

    impl Fixture {
        fn path(&self, name: &str) -> String {
            self.root.join(name).display().to_string()
        }

        /// A file row in the searched folder, with no size or vector.
        fn insert(&self, name: &str, kind: &str) -> i64 {
            let path = self.path(name);
            self.db
                .write(|tx| {
                    let folder: i64 = tx.query_row("SELECT id FROM folders", [], |r| r.get(0))?;
                    tx.execute(
                        "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                         VALUES (?1, ?2, ?3, ?4, 1, 1)",
                        (folder, path, name, kind),
                    )?;
                    Ok(tx.last_insert_rowid())
                })
                .unwrap()
        }

        /// A photo with its size and, if given, its vector.
        fn photo(&self, name: &str, width: u32, height: u32, vector: Option<&[f32]>) -> i64 {
            let id = self.insert(name, "image");
            let data = PhotoData {
                width,
                height,
                hash: vec![1],
                thumbnail: None,
                vector: vector.and_then(Quantized::from_unit),
            };
            self.db
                .write(|tx| photos::save(tx, id, MODEL, &data))
                .unwrap();
            id
        }

        fn add(&self, name: &str, vector: &[f32]) -> i64 {
            self.photo(name, 300, 200, Some(vector))
        }

        fn delete(&self, id: i64) {
            self.db
                .write(|tx| {
                    tx.execute("DELETE FROM files WHERE id = ?1", [id])?;
                    Ok(())
                })
                .unwrap();
        }

        fn find(&self, name: &str, limit: usize) -> Result<Vec<String>, ApiError> {
            let hits = find(&self.db, &self.index, &self.path(name), limit)?;
            Ok(hits.into_iter().map(|h| h.file.name).collect())
        }

        fn error(&self, name: &str) -> (&'static str, String) {
            let err = self.find(name, 5).unwrap_err();
            (err.code, err.message)
        }
    }

    #[test]
    fn the_starting_photo_is_never_in_the_list() {
        let f = fixture();
        f.add("a.jpg", &[1.0, 0.0]);
        f.add("b.jpg", &[0.9, 0.436]);
        f.add("c.jpg", &[0.8, 0.6]);
        assert_eq!(f.find("a.jpg", 10).unwrap(), ["b.jpg", "c.jpg"]);
    }

    #[test]
    fn photos_that_look_different_are_left_out() {
        let f = fixture();
        f.add("a.jpg", &[1.0, 0.0]);
        f.add("close.jpg", &[0.72, 0.694]);
        f.add("too-far.jpg", &[0.68, 0.733]);
        f.add("unrelated.jpg", &[0.0, 1.0]);
        assert_eq!(f.find("a.jpg", 10).unwrap(), ["close.jpg"]);
    }

    #[test]
    fn a_copy_with_the_same_vector_comes_first() {
        let f = fixture();
        f.add("a.jpg", &[0.6, 0.8]);
        f.add("other.jpg", &[0.8, 0.6]);
        f.add("copy.jpg", &[0.6, 0.8]);
        let hits = find(&f.db, &f.index, &f.path("a.jpg"), 5).unwrap();
        assert_eq!(hits[0].file.name, "copy.jpg");
        assert!(hits[0].score > 0.99, "{}", hits[0].score);
        assert_eq!(hits[1].file.name, "other.jpg");
    }

    #[test]
    fn a_deleted_photo_is_not_returned() {
        let f = fixture();
        f.add("a.jpg", &[1.0, 0.0]);
        let copy = f.add("copy.jpg", &[1.0, 0.0]);
        f.add("c.jpg", &[0.8, 0.6]);
        assert_eq!(f.find("a.jpg", 1).unwrap(), ["copy.jpg"]);
        f.delete(copy);
        assert_eq!(f.find("a.jpg", 5).unwrap(), ["c.jpg"]);
    }

    #[test]
    fn the_limit_is_at_most_the_photo_maximum() {
        let f = fixture();
        f.add("a.jpg", &[1.0, 0.0]);
        for i in 0..30 {
            f.add(&format!("p{i}.jpg"), &[0.8, 0.6]);
        }
        assert_eq!(f.find("a.jpg", 3).unwrap().len(), 3);
        assert_eq!(f.find("a.jpg", 100).unwrap().len(), MAX_PHOTOS);
    }

    #[test]
    fn a_file_outside_the_searched_folders_is_not_found() {
        let f = fixture();
        let err = find(&f.db, &f.index, &f.path("../elsewhere.jpg"), 5).unwrap_err();
        assert_eq!(err.code, error_code::NOT_FOUND);
        assert!(err.message.contains("searched"));
    }

    #[test]
    fn a_file_that_is_not_a_photo_is_refused() {
        let f = fixture();
        f.insert("notes.txt", "text");
        f.insert("scan.tif", "image");
        let (code, message) = f.error("notes.txt");
        assert_eq!(code, error_code::INVALID);
        assert!(message.contains("not a photo"));
        assert_eq!(f.error("scan.tif").0, error_code::INVALID);
    }

    #[test]
    fn a_photo_that_is_not_indexed_yet_is_busy() {
        let f = fixture();
        f.insert("unseen.jpg", "image");
        f.photo("no-vector.jpg", 300, 200, None);
        for name in ["unseen.jpg", "no-vector.jpg"] {
            let (code, message) = f.error(name);
            assert_eq!(code, error_code::BUSY, "{name}");
            assert!(message.contains("spotcast status"));
        }
    }

    #[test]
    fn a_photo_under_128_pixels_is_too_small() {
        let f = fixture();
        f.photo("icon.png", 64, 64, None);
        let (code, message) = f.error("icon.png");
        assert_eq!(code, error_code::INVALID);
        assert!(message.contains("too small"));
    }

    #[test]
    fn the_checks_run_in_order() {
        // A small non-photo is refused as a non-photo, and a small photo as too small.
        let f = fixture();
        f.insert("small.tif", "image");
        f.photo("icon.png", 64, 64, None);
        assert!(f.error("small.tif").1.contains("not a photo"));
        assert!(f.error("icon.png").1.contains("too small"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_photo_is_followed() {
        let f = fixture();
        f.add("a.jpg", &[1.0, 0.0]);
        f.add("b.jpg", &[0.8, 0.6]);
        // The link must point at a real file, or it cannot be resolved.
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(f.root.join(name), b"x").unwrap();
        }
        std::os::unix::fs::symlink(f.root.join("a.jpg"), f.root.join("link.jpg")).unwrap();
        let hits = find(&f.db, &f.index, &f.path("link.jpg"), 5).unwrap();
        assert_eq!(hits[0].file.name, "b.jpg");
    }
}
