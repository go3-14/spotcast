use std::collections::HashSet;

use spotcast_core::embed;
use spotcast_core::text::{self, Section};
use spotcast_core::vectors::Quantized;
use spotcast_core::{ChangeSink, Database, FileChange};

use super::*;

const MODEL: &str = "test/v1";
const NEVER: &dyn Fn() -> bool = &|| false;

struct Fixture {
    dir: tempfile::TempDir,
    db: Database,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("spotcast.db")).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO folders (path, added_at) VALUES ('f', 0)", [])?;
        Ok(())
    })
    .unwrap();
    Fixture { dir, db }
}

impl Fixture {
    /// A file with one section and one passage per vector, and the vectors of the model.
    /// Replaces the text and the vectors of a file. Its old passages go with their vectors.
    fn replace_vectors(&self, file: i64, name: &str, vectors: &[[f32; 2]], salt: u8) {
        let sections: Vec<Section> = (0..vectors.len())
            .map(|i| Section {
                text: format!("{name} new part {i}"),
                ..Section::default()
            })
            .collect();
        self.db
            .write(|tx| text::store(tx, file, Some(&[file as u8, salt]), &sections))
            .unwrap();
        let expected: Vec<i64> = embed::sections_of(&self.db.reader().unwrap(), file)
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        let cuts: Vec<(i64, Vec<std::ops::Range<usize>>)> = self
            .db
            .reader()
            .map(|c| embed::sections_of(&c, file).unwrap())
            .unwrap()
            .iter()
            .map(|s| (s.id, std::iter::once(0..s.text.len()).collect()))
            .collect();
        self.db
            .write(|tx| embed::save_passages(tx, file, MODEL, &expected, &cuts))
            .unwrap();
        let ids =
            embed::pending_ids(&self.db.reader().unwrap(), MODEL, file, 0, 1_000_000).unwrap();
        let saved: Vec<(i64, Quantized)> = ids
            .iter()
            .zip(vectors)
            .map(|(&id, v)| (id, Quantized::from_unit(v).unwrap()))
            .collect();
        self.db
            .write(|tx| embed::save_vectors(tx, MODEL, &saved))
            .unwrap();
    }

    fn add(&self, name: &str, vectors: &[[f32; 2]]) -> i64 {
        let path = self.dir.path().join(name).display().to_string();
        let file = self
            .db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (1, ?1, ?2, 'text', 1, 1)",
                    (path, name),
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap();
        let sections: Vec<Section> = (0..vectors.len())
            .map(|i| Section {
                text: format!("{name} part {i}"),
                ..Section::default()
            })
            .collect();
        self.db
            .write(|tx| text::store(tx, file, Some(&[file as u8]), &sections))
            .unwrap();
        let expected = embed::sections_of(&self.db.reader().unwrap(), file)
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>();
        let cuts: Vec<(i64, Vec<std::ops::Range<usize>>)> = self
            .db
            .reader()
            .map(|c| embed::sections_of(&c, file).unwrap())
            .unwrap()
            .iter()
            .map(|s| (s.id, std::iter::once(0..s.text.len()).collect()))
            .collect();
        self.db
            .write(|tx| embed::save_passages(tx, file, MODEL, &expected, &cuts))
            .unwrap();
        let ids =
            embed::pending_ids(&self.db.reader().unwrap(), MODEL, file, 0, 1_000_000).unwrap();
        let saved: Vec<(i64, Quantized)> = ids
            .iter()
            .zip(vectors)
            .map(|(&id, v)| (id, Quantized::from_unit(v).unwrap()))
            .collect();
        self.db
            .write(|tx| embed::save_vectors(tx, MODEL, &saved))
            .unwrap();
        file
    }

    fn rewrite(&self, file: i64, text: &str) {
        let sections = vec![Section {
            text: text.to_string(),
            ..Section::default()
        }];
        self.db
            .write(|tx| text::store(tx, file, Some(&[9]), &sections))
            .unwrap();
    }

    fn delete(&self, file: i64) {
        self.db
            .write(|tx| {
                tx.execute("DELETE FROM files WHERE id = ?1", [file])?;
                Ok(())
            })
            .unwrap();
    }
}

fn search(index: &PassageIndex, f: &Fixture, query: &[f32], limit: usize) -> Vec<(String, f32)> {
    let conn = f.db.reader().unwrap();
    index.refresh(&conn).unwrap();
    index
        .search(&conn, query, limit, 0.5, None, NEVER)
        .unwrap()
        .into_iter()
        .map(|h| (h.file.name, h.score))
        .collect()
}

fn names(hits: &[(String, f32)]) -> Vec<&str> {
    hits.iter().map(|(n, _)| n.as_str()).collect()
}

#[test]
fn each_file_appears_once_with_its_best_passage() {
    let f = fixture();
    let index = PassageIndex::new(MODEL);
    assert!(search(&index, &f, &[1.0, 0.0], 5).is_empty());
    f.add("a.txt", &[[0.6, 0.8], [1.0, 0.0]]);
    f.add("b.txt", &[[0.9, 0.436]]);
    f.add("c.txt", &[[0.0, 1.0]]);
    let hits = search(&index, &f, &[1.0, 0.0], 5);
    assert_eq!(names(&hits), ["a.txt", "b.txt"]);
    assert!((hits[0].1 - 1.0).abs() < 0.01, "a's best passage scores 1");
    assert_eq!(index.len(), 4);
}

#[test]
fn passages_of_one_file_do_not_push_other_files_out() {
    let f = fixture();
    let index = PassageIndex::new(MODEL);
    let crowd: Vec<[f32; 2]> = vec![[1.0, 0.0]; 12];
    f.add("crowd.txt", &crowd);
    f.add("quiet.txt", &[[0.6, 0.8]]);
    assert_eq!(names(&search(&index, &f, &[1.0, 0.0], 1)), ["crowd.txt"]);
    assert_eq!(
        names(&search(&index, &f, &[1.0, 0.0], 2)),
        ["crowd.txt", "quiet.txt"]
    );
}

#[test]
fn only_the_files_in_the_set_are_considered() {
    let f = fixture();
    let index = PassageIndex::new(MODEL);
    f.add("best.txt", &[[1.0, 0.0]]);
    let other = f.add("other.txt", &[[0.9, 0.436]]);
    let conn = f.db.reader().unwrap();
    index.refresh(&conn).unwrap();
    let only: HashSet<i64> = [other].into_iter().collect();
    let hits = index
        .search(&conn, &[1.0, 0.0], 5, 0.5, Some(&only), NEVER)
        .unwrap();
    assert_eq!(
        hits.iter()
            .map(|h| h.file.name.as_str())
            .collect::<Vec<_>>(),
        ["other.txt"]
    );
}

#[test]
fn deleted_and_rewritten_files_are_not_returned() {
    let f = fixture();
    let index = PassageIndex::new(MODEL);
    let a = f.add("a.txt", &[[1.0, 0.0]]);
    f.add("b.txt", &[[0.99, 0.141]]);
    assert_eq!(
        names(&search(&index, &f, &[1.0, 0.0], 2)),
        ["a.txt", "b.txt"]
    );
    // The database no longer has a's passage, though memory still does.
    f.delete(a);
    assert_eq!(names(&search(&index, &f, &[1.0, 0.0], 2)), ["b.txt"]);
    assert_eq!(index.len(), 1);

    let b = f.add("c.txt", &[[1.0, 0.0]]);
    assert_eq!(names(&search(&index, &f, &[1.0, 0.0], 1)), ["c.txt"]);
    f.rewrite(b, "new text");
    assert_eq!(names(&search(&index, &f, &[1.0, 0.0], 1)), ["b.txt"]);
}

#[test]
fn a_removed_file_frees_its_passages_in_memory() {
    let f = fixture();
    let index = PassageIndex::new(MODEL);
    let a = f.add("a.txt", &[[1.0, 0.0], [0.9, 0.4]]);
    f.add("b.txt", &[[0.8, 0.6]]);
    search(&index, &f, &[1.0, 0.0], 5);
    assert_eq!(index.len(), 3);
    index.apply(&[FileChange::Removed(a)]);
    assert_eq!(index.len(), 1);
}

#[test]
fn vectors_of_another_model_key_are_never_used() {
    let f = fixture();
    f.add("a.txt", &[[1.0, 0.0]]);
    let other = PassageIndex::new("other/v1");
    assert!(search(&other, &f, &[1.0, 0.0], 5).is_empty());
    assert!(other.is_empty());
}

#[test]
fn a_file_with_thousands_of_passages_does_not_hide_a_small_one() {
    let f = fixture();
    let index = PassageIndex::new(MODEL);
    let big: Vec<[f32; 2]> = vec![[1.0, 0.0]; 5000];
    f.add("big.txt", &big);
    f.add("small.txt", &[[0.9, 0.436]]);
    assert_eq!(
        names(&search(&index, &f, &[1.0, 0.0], 2)),
        ["big.txt", "small.txt"]
    );
    assert_eq!(names(&search(&index, &f, &[1.0, 0.0], 1)), ["big.txt"]);
}

#[test]
fn one_search_finds_a_rewritten_file_whose_old_passages_are_all_gone() {
    let f = fixture();
    let index = PassageIndex::new(MODEL);
    let big = f.add("big.txt", &vec![[1.0, 0.0]; 500]);
    f.add("other.txt", &[[0.6, 0.8]]);
    assert_eq!(
        names(&search(&index, &f, &[1.0, 0.0], 2)),
        ["big.txt", "other.txt"]
    );
    assert_eq!(index.len(), 501);

    // The file is rewritten: its new passages match a little less well than the old ones.
    f.replace_vectors(big, "big.txt", &[[0.8, 0.6]; 3], 0xBB);
    let hits = search(&index, &f, &[1.0, 0.0], 2);
    assert_eq!(names(&hits), ["big.txt", "other.txt"]);
    assert!(
        (hits[0].1 - 0.8).abs() < 0.01,
        "the best new passage is found"
    );
    // Memory holds the new passages and the other file only.
    assert_eq!(index.len(), 4);
}

/// The emptied file had the newest rows, so the largest `seq` left in the table is older
/// than every one of its passages in memory.
#[test]
fn one_search_clears_the_newest_file_once_it_is_emptied() {
    let f = fixture();
    let index = PassageIndex::new(MODEL);
    f.add("other.txt", &[[0.6, 0.8]]);
    let big = f.add("big.txt", &vec![[1.0, 0.0]; 500]);
    assert_eq!(search(&index, &f, &[1.0, 0.0], 2).len(), 2);

    f.replace_vectors(big, "big.txt", &[], 0xCC);
    assert_eq!(names(&search(&index, &f, &[1.0, 0.0], 2)), ["other.txt"]);
    assert_eq!(index.len(), 1);
}
