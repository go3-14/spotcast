use rusqlite::{Connection, TransactionBehavior};

use crate::error::{Error, Result};

/// The SQL of each schema version. Entry `n` brings the database to version `n + 1`.
pub(crate) const MIGRATIONS: &[&str] = &[
    include_str!("migrations/0001_initial.sql"),
    include_str!("migrations/0002_photo_vectors.sql"),
    include_str!("migrations/0003_usage.sql"),
    include_str!("migrations/0004_scanned_pages.sql"),
    include_str!("migrations/0005_passage_embeddings.sql"),
    include_str!("migrations/0006_image_text.sql"),
    include_str!("migrations/0007_scanned_pdf_ocr.sql"),
    include_str!("migrations/0008_ocr_meaning.sql"),
];

/// Applies every migration after the one the database is at. Each runs in its own
/// IMMEDIATE transaction, which also sets `user_version`. The version is read again
/// inside the transaction, so two processes starting together apply each step once.
pub(crate) fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    let latest = migrations.len() as i64;
    for (index, sql) in migrations.iter().enumerate() {
        let target = index as i64 + 1;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if current > latest {
            return Err(Error::NewerDatabase {
                found: current,
                supported: latest,
            });
        }
        if current < target {
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", target)?;
        }
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
            == 1
    }

    const THREE: &[&str] = &[
        "CREATE TABLE step1 (x INTEGER); INSERT INTO step1 VALUES (1);",
        "CREATE TABLE step2 (x INTEGER);",
        "CREATE TABLE step3 (x INTEGER);",
    ];

    #[test]
    fn migrates_from_empty() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        assert_eq!(version(&conn), MIGRATIONS.len() as i64);
        assert!(table_exists(&conn, "files"));
    }

    #[test]
    fn usage_has_the_kind_key_score_and_time_columns() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        let columns = |table: &str| -> Vec<String> {
            let mut stmt = conn
                .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .unwrap();
            let names: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|name| name.unwrap())
                .collect();
            names
        };
        assert_eq!(columns("usage"), ["kind", "key", "score", "used_at"]);
        // The kind is checked by the database itself.
        let bad = conn.execute(
            "INSERT INTO usage (kind, key, score, used_at) VALUES ('folder', 'x', 1, 0)",
            [],
        );
        assert!(bad.is_err());
    }

    #[test]
    fn synthetic_steps_apply_from_each_starting_version() {
        for start in 0..=2 {
            let mut conn = Connection::open_in_memory().unwrap();
            migrate(&mut conn, &THREE[..start]).unwrap();
            assert_eq!(version(&conn), start as i64);
            // Re-running the earlier steps would fail, since they create tables.
            migrate(&mut conn, THREE).unwrap();
            assert_eq!(version(&conn), 3);
            assert!(table_exists(&conn, "step3"));
        }
    }

    #[test]
    fn failing_step_rolls_back_only_itself() {
        let bad: &[&str] = &[
            "CREATE TABLE a (x INTEGER); INSERT INTO a VALUES (1);",
            "CREATE TABLE b (x INTEGER); INSERT INTO b VALUES (1); NOT SQL AT ALL;",
        ];
        let mut conn = Connection::open_in_memory().unwrap();
        assert!(migrate(&mut conn, bad).is_err());
        assert_eq!(version(&conn), 1);
        assert!(table_exists(&conn, "a"));
        assert!(!table_exists(&conn, "b"));
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM a", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn version_four_database_keeps_its_data_and_gets_passage_embeddings() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        migrate(&mut conn, &MIGRATIONS[..4]).unwrap();
        conn.execute_batch(
            "INSERT INTO folders (path, added_at) VALUES ('/f', 0); \
             INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
               VALUES (1, '/f/a.txt', 'a.txt', 'text', 1, 1); \
             INSERT INTO sections (file_id, ord, text) VALUES (1, 0, 'hello world'); \
             INSERT INTO passages (section_id, ord, start_byte, end_byte) VALUES (1, 0, 0, 5);",
        )
        .unwrap();

        migrate(&mut conn, MIGRATIONS).unwrap();
        assert_eq!(version(&conn), MIGRATIONS.len() as i64);
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count("SELECT count(*) FROM sections"), 1);
        assert_eq!(count("SELECT count(*) FROM passages"), 1);
        assert_eq!(count("SELECT count(*) FROM passage_vectors"), 0);
        assert!(table_exists(&conn, "embedded_files"));

        // The new vectors have a seq, and go with their passage.
        conn.execute(
            "INSERT INTO passage_vectors (passage_id, model, scale, vector) \
             VALUES (1, 'm', 1.0, x'00')",
            [],
        )
        .unwrap();
        assert_eq!(count("SELECT seq FROM passage_vectors"), 1);
        conn.execute("DELETE FROM sections", []).unwrap();
        assert_eq!(count("SELECT count(*) FROM passage_vectors"), 0);
    }

    #[test]
    fn version_five_database_gets_picture_text_off_by_default() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        migrate(&mut conn, &MIGRATIONS[..5]).unwrap();
        conn.execute_batch(
            "INSERT INTO folders (path, added_at) VALUES ('/f', 0); \
             INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
               VALUES (1, '/f/a.png', 'a.png', 'image', 1, 1);",
        )
        .unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        let on: i64 = conn
            .query_row("SELECT read_images FROM folders", [], |r| r.get(0))
            .unwrap();
        assert_eq!(on, 0);
        assert!(table_exists(&conn, "image_text"));
    }

    #[test]
    fn version_seven_database_gets_its_ocr_text_cut_again_and_no_other_file() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        migrate(&mut conn, &MIGRATIONS[..7]).unwrap();
        conn.execute_batch(
            "INSERT INTO folders (path, added_at) VALUES ('/f', 0); \
             INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) VALUES \
               (1, '/f/a.png', 'a.png', 'image', 1, 1), \
               (1, '/f/b.pdf', 'b.pdf', 'pdf', 1, 1), \
               (1, '/f/c.txt', 'c.txt', 'text', 1, 1); \
             INSERT INTO sections (file_id, ord, text, ocr) VALUES \
               (1, 0, 'A', 1), (2, 0, 'STOP ahead', 1), (3, 0, 'hello world', 0); \
             INSERT INTO passages (section_id, ord, start_byte, end_byte) VALUES \
               (1, 0, 0, 1), (2, 0, 0, 4), (3, 0, 0, 5); \
             INSERT INTO passage_vectors (passage_id, model, scale, vector) VALUES \
               (1, 'm', 1.0, x'00'), (2, 'm', 1.0, x'00'), (3, 'm', 1.0, x'00'); \
             INSERT INTO embedded_files (file_id, model, done) VALUES (1, 'm', 1), (2, 'm', 1), (3, 'm', 1);",
        )
        .unwrap();

        migrate(&mut conn, MIGRATIONS).unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        // The picture and the OCR PDF lose their passages, vectors and state; the text file keeps all three.
        assert_eq!(count("SELECT count(*) FROM passages"), 1);
        assert_eq!(count("SELECT count(*) FROM passage_vectors"), 1);
        assert_eq!(count("SELECT count(*) FROM embedded_files"), 1);
        assert_eq!(count("SELECT file_id FROM embedded_files"), 3);
        assert_eq!(count("SELECT count(*) FROM sections"), 3);
    }

    #[test]
    fn newer_version_is_refused() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 9).unwrap();
        match migrate(&mut conn, THREE) {
            Err(Error::NewerDatabase { found, supported }) => {
                assert_eq!((found, supported), (9, 3));
            }
            other => panic!("expected NewerDatabase, got {other:?}"),
        }
        assert_eq!(version(&conn), 9);
    }
}
