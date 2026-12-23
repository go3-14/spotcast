use super::*;
use crate::db::Database;
use crate::db::test_support::temp_db;
use crate::text::{self, Section};
use rusqlite::params;

const MODEL: &str = "test/one";

/// A folder with one file per name. Returns the file ids, in order.
fn files(db: &Database, dir: &std::path::Path, names: &[&str]) -> Vec<i64> {
    db.write(|tx| {
        tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
        let folder = tx.last_insert_rowid();
        let mut ids = Vec::new();
        for name in names {
            let path = dir.join(name).display().to_string();
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, ?2, ?3, 'text', 1, 1)",
                (folder, path, name),
            )?;
            ids.push(tx.last_insert_rowid());
        }
        Ok(ids)
    })
    .unwrap()
}

/// Stores sections for a file the way the text job does, with a made-up hash.
fn store_text(db: &Database, file: i64, texts: &[&str], hash: u8) {
    let sections: Vec<Section> = texts
        .iter()
        .map(|t| Section {
            text: t.to_string(),
            ..Section::default()
        })
        .collect();
    db.write(|tx| text::store(tx, file, Some(&[hash]), &sections))
        .unwrap();
}

fn count(db: &Database, sql: &str) -> i64 {
    db.reader()
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn embed_jobs(db: &Database, file: i64) -> i64 {
    count(
        db,
        &format!("SELECT count(*) FROM jobs WHERE file_id = {file} AND kind = 'embed'"),
    )
}

/// Cuts every section of a file into one passage each, as the engine would.
fn cut_all(db: &Database, file: i64, model: &str) -> bool {
    let sections = db.reader().map(|c| sections_of(&c, file).unwrap()).unwrap();
    let expected: Vec<i64> = sections.iter().map(|s| s.id).collect();
    let cuts: Vec<(i64, Vec<Range<usize>>)> = sections
        .iter()
        .map(|s| (s.id, std::iter::once(0..s.text.len()).collect()))
        .collect();
    db.write(|tx| save_passages(tx, file, model, &expected, &cuts))
        .unwrap()
}

fn quantized(value: f32) -> Quantized {
    Quantized::from_unit(&[value, 1.0]).unwrap()
}

#[test]
fn enqueue_missing_queues_only_files_with_text_that_need_passages() {
    let (dir, db) = temp_db();
    let ids = files(&db, dir.path(), &["a.txt", "b.txt", "c.txt", "d.txt"]);
    store_text(&db, ids[0], &["alpha"], 1);
    store_text(&db, ids[1], &["beta"], 2);
    store_text(&db, ids[2], &[], 3);
    // d has no sections at all.
    db.write(|tx| {
        tx.execute(
            "UPDATE jobs SET state = 'failed' WHERE file_id = ?1",
            [ids[1]],
        )?;
        Ok(())
    })
    .unwrap();
    // a is finished for this key, so it needs nothing.
    cut_all(&db, ids[0], MODEL);
    db.write(|tx| mark_done(tx, ids[0], MODEL)).unwrap();
    db.write(|tx| {
        tx.execute(
            "DELETE FROM jobs WHERE file_id = ?1 AND kind = 'embed'",
            [ids[0]],
        )?;
        Ok(())
    })
    .unwrap();
    // b has a failed job, so it is left alone. c and d have no text.
    let queued = db.write(|tx| enqueue_missing(tx, MODEL)).unwrap();
    assert_eq!(queued, 0);
    assert_eq!(embed_jobs(&db, ids[0]), 0);
    assert_eq!(embed_jobs(&db, ids[1]), 1, "the failed job stays");
    // Once the failed job is gone, b is queued; a is still finished, not queued.
    db.write(|tx| {
        tx.execute(
            "DELETE FROM jobs WHERE file_id = ?1 AND kind = 'embed'",
            [ids[1]],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(db.write(|tx| enqueue_missing(tx, MODEL)).unwrap(), 1);
    assert_eq!(embed_jobs(&db, ids[1]), 1);
    assert_eq!(embed_jobs(&db, ids[0]), 0);
    // Another key means every file with text needs its passages again, unless it has a job.
    assert_eq!(db.write(|tx| enqueue_missing(tx, "other")).unwrap(), 1);
    assert_eq!(embed_jobs(&db, ids[0]), 1);
}

#[test]
fn save_passages_refuses_sections_that_changed_since_they_were_read() {
    let (dir, db) = temp_db();
    let file = files(&db, dir.path(), &["a.txt"])[0];
    store_text(&db, file, &["one", "two"], 1);
    let before = sections_of(&db.reader().unwrap(), file).unwrap();
    let old_ids: Vec<i64> = before.iter().map(|s| s.id).collect();
    // The file is rewritten: the same text, but new section ids.
    store_text(&db, file, &["one", "two"], 2);
    let cuts: Vec<(i64, Vec<Range<usize>>)> = old_ids
        .iter()
        .map(|&id| (id, std::iter::once(0..3).collect()))
        .collect();
    let saved = db
        .write(|tx| save_passages(tx, file, MODEL, &old_ids, &cuts))
        .unwrap();
    assert!(!saved);
    assert_eq!(count(&db, "SELECT count(*) FROM passages"), 0);
    assert_eq!(count(&db, "SELECT count(*) FROM embedded_files"), 0);
}

#[test]
fn passages_and_vectors_follow_the_sections_and_the_model() {
    let (dir, db) = temp_db();
    let file = files(&db, dir.path(), &["a.txt"])[0];
    store_text(&db, file, &["first part", "second part"], 1);
    assert!(cut_all(&db, file, MODEL));
    assert_eq!(
        cut_state(&db.reader().unwrap(), file).unwrap(),
        Some((MODEL.into(), false))
    );
    assert_eq!(count(&db, "SELECT count(*) FROM passages"), 2);

    let pending = db
        .reader()
        .map(|c| pending_ids(&c, MODEL, file, 0, 16).unwrap())
        .unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.windows(2).all(|w| w[0] < w[1]), "in id order");
    db.write(|tx| save_vectors(tx, MODEL, &[(pending[0], quantized(0.5))]))
        .unwrap();
    assert_eq!(
        db.reader()
            .map(|c| pending_ids(&c, MODEL, file, 0, 16).unwrap())
            .unwrap(),
        vec![pending[1]]
    );
    // A vector for a passage that is gone is skipped.
    db.write(|tx| save_vectors(tx, MODEL, &[(999_999, quantized(0.5))]))
        .unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM passage_vectors"), 1);

    let rows = db
        .reader()
        .map(|c| vectors_after(&c, MODEL, 0, 10).unwrap())
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].file_id, file);
    assert!(
        vectors_after(&db.reader().unwrap(), "other", 0, 10)
            .unwrap()
            .is_empty()
    );

    db.write(|tx| save_vectors(tx, MODEL, &[(pending[1], quantized(0.2))]))
        .unwrap();
    db.write(|tx| mark_done(tx, file, MODEL)).unwrap();
    assert_eq!(
        cut_state(&db.reader().unwrap(), file).unwrap(),
        Some((MODEL.into(), true))
    );
}

#[test]
fn current_hits_drop_passages_whose_section_was_rewritten() {
    let (dir, db) = temp_db();
    let file = files(&db, dir.path(), &["a.txt"])[0];
    store_text(&db, file, &["kept words"], 1);
    cut_all(&db, file, MODEL);
    let passage = db
        .reader()
        .map(|c| pending_ids(&c, MODEL, file, 0, 1).unwrap()[0])
        .unwrap();
    db.write(|tx| save_vectors(tx, MODEL, &[(passage, quantized(0.5))]))
        .unwrap();
    let seq = vectors_after(&db.reader().unwrap(), MODEL, 0, 10).unwrap()[0].seq;

    let conn = db.reader().unwrap();
    let hit = current_hits(&conn, MODEL, &[(passage, seq), (passage, seq + 1)]).unwrap();
    assert_eq!(hit[0].as_ref().map(|f| f.id), Some(file));
    assert!(hit[1].is_none(), "a different seq is not the same vector");
    drop(conn);

    store_text(&db, file, &["new words"], 2);
    let conn = db.reader().unwrap();
    assert_eq!(
        current_hits(&conn, MODEL, &[(passage, seq)]).unwrap(),
        vec![None]
    );
}

#[test]
fn changing_the_text_leaves_no_old_rows_and_an_unchanged_hash_leaves_all() {
    let (dir, db) = temp_db();
    let file = files(&db, dir.path(), &["a.txt"])[0];
    store_text(&db, file, &["one"], 1);
    assert_eq!(embed_jobs(&db, file), 1);
    cut_all(&db, file, MODEL);
    db.write(|tx| mark_done(tx, file, MODEL)).unwrap();
    // The same hash: nothing changes, not even the row.
    store_text(&db, file, &["one"], 1);
    assert_eq!(
        cut_state(&db.reader().unwrap(), file).unwrap(),
        Some((MODEL.into(), true))
    );
    // A new hash: the row and the passages go, and the file is queued again.
    store_text(&db, file, &["two"], 2);
    assert_eq!(cut_state(&db.reader().unwrap(), file).unwrap(), None);
    assert_eq!(count(&db, "SELECT count(*) FROM passages"), 0);
    assert_eq!(embed_jobs(&db, file), 1);
}

#[test]
fn an_emptied_or_cleared_file_has_no_passages_rows_or_jobs() {
    let (dir, db) = temp_db();
    let ids = files(&db, dir.path(), &["a.txt", "b.txt"]);
    for &file in &ids {
        store_text(&db, file, &["words"], 1);
        cut_all(&db, file, MODEL);
        let passage = db
            .reader()
            .map(|c| pending_ids(&c, MODEL, file, 0, 1).unwrap())
            .unwrap();
        db.write(|tx| save_vectors(tx, MODEL, &[(passage[0], quantized(0.5))]))
            .unwrap();
    }
    store_text(&db, ids[0], &[], 2);
    db.write(|tx| text::clear(tx, ids[1])).unwrap();
    for &file in &ids {
        assert_eq!(cut_state(&db.reader().unwrap(), file).unwrap(), None);
        assert_eq!(embed_jobs(&db, file), 0);
    }
    assert_eq!(count(&db, "SELECT count(*) FROM passages"), 0);
    assert_eq!(count(&db, "SELECT count(*) FROM passage_vectors"), 0);
}

#[test]
fn deleting_a_file_deletes_everything_about_it() {
    let (dir, db) = temp_db();
    let file = files(&db, dir.path(), &["a.txt"])[0];
    store_text(&db, file, &["words"], 1);
    cut_all(&db, file, MODEL);
    let passage = db
        .reader()
        .map(|c| pending_ids(&c, MODEL, file, 0, 1).unwrap()[0])
        .unwrap();
    db.write(|tx| save_vectors(tx, MODEL, &[(passage, quantized(0.5))]))
        .unwrap();
    db.write(|tx| {
        tx.execute("DELETE FROM files WHERE id = ?1", [file])?;
        Ok(())
    })
    .unwrap();
    for table in [
        "sections",
        "passages",
        "passage_vectors",
        "embedded_files",
        "jobs",
    ] {
        assert_eq!(
            count(&db, &format!("SELECT count(*) FROM {table}")),
            0,
            "{table}"
        );
    }
}

#[test]
fn pending_ids_uses_indexes_and_scans_no_table() {
    let (dir, db) = temp_db();
    let file = files(&db, dir.path(), &["a.txt"])[0];
    store_text(&db, file, &["one", "two"], 1);
    let conn = db.reader().unwrap();
    let mut stmt = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {PENDING_SQL}"))
        .unwrap();
    let details: Vec<String> = stmt
        .query_map(params![MODEL, file, 0, 16], |r| r.get::<_, String>(3))
        .unwrap()
        .map(|d| d.unwrap())
        .collect();
    assert!(!details.is_empty());
    for d in &details {
        assert!(!d.starts_with("SCAN "), "a table is scanned: {d}");
    }
    let text = details.join("\n");
    assert!(text.contains("sections"), "{text}");
    assert!(text.contains("passages"), "{text}");
    assert!(text.contains("passage_vectors"), "{text}");
}

#[test]
fn ocr_text_needs_three_words_of_three_letters_at_the_limit() {
    // Two such words are not enough, three are.
    assert!(!enough_ocr_words("STOP"));
    assert!(!enough_ocr_words("STOP ahead"));
    assert!(enough_ocr_words("STOP ahead here"));
    assert!(enough_ocr_words("virgin atlantic WHIRLPOOL"));
}

#[test]
fn stray_labels_and_numbers_are_not_words() {
    assert!(!enough_ocr_words("A"));
    assert!(!enough_ocr_words("8037 8037"));
    assert!(!enough_ocr_words("W204 A1 ab cd"));
    assert!(!enough_ocr_words(""));
    // A word needs three letters; digits split words and do not count.
    assert!(!enough_ocr_words("abc123def456gh"));
    assert!(enough_ocr_words("abc123def456ghi"));
}

#[test]
fn letters_count_in_any_script() {
    assert!(enough_ocr_words("Ångström Café naïve"));
    assert!(enough_ocr_words("東京都 新宿駅 ホテル出口"));
    assert!(!enough_ocr_words("東京 駅 ホテル 出口"));
}
