//! The index as sorted lines that name everything by content and never by row id.

use std::path::Path;

use rusqlite::Connection;
use rusqlite::types::ValueRef;

const QUERIES: &[(&str, &str)] = &[
    ("folder", "SELECT path, state, read_images FROM folders"),
    (
        "file",
        "SELECT f.path, f.kind, f.size, f.mtime_ns, f.content_hash, p.path \
         FROM files f LEFT JOIN files p ON p.id = f.parent_id",
    ),
    (
        "section",
        "SELECT f.path, s.ord, s.start_line, s.page, s.heading, s.ocr, s.text \
         FROM sections s JOIN files f ON f.id = s.file_id",
    ),
    (
        "passage",
        "SELECT f.path, s.ord, p.ord, p.start_byte, p.end_byte \
         FROM passages p JOIN sections s ON s.id = p.section_id JOIN files f ON f.id = s.file_id",
    ),
    (
        "passage_vector",
        "SELECT f.path, s.ord, p.ord, v.model, v.scale, v.vector FROM passage_vectors v \
         JOIN passages p ON p.id = v.passage_id JOIN sections s ON s.id = p.section_id \
         JOIN files f ON f.id = s.file_id",
    ),
    (
        "image",
        "SELECT f.path, i.width, i.height, i.orientation FROM images i JOIN files f ON f.id = i.file_id",
    ),
    (
        "thumbnail",
        "SELECT f.path, t.jpeg FROM thumbnails t JOIN files f ON f.id = t.file_id",
    ),
    (
        "image_vector",
        "SELECT f.path, v.model, v.scale, v.vector FROM image_vectors v JOIN files f ON f.id = v.file_id",
    ),
    (
        "image_text",
        "SELECT f.path, t.engine, t.hash FROM image_text t JOIN files f ON f.id = t.file_id",
    ),
    (
        "scanned_page",
        "SELECT f.path, p.page, p.engine FROM scanned_pages p JOIN files f ON f.id = p.file_id",
    ),
    (
        "embedded_file",
        "SELECT f.path, e.model, e.done FROM embedded_files e JOIN files f ON f.id = e.file_id",
    ),
    (
        "job",
        "SELECT f.path, j.kind, j.state FROM jobs j JOIN files f ON f.id = j.file_id",
    ),
    ("setting", "SELECT key, value FROM settings"),
];

fn text(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => "-".into(),
        ValueRef::Integer(n) => n.to_string(),
        ValueRef::Real(x) => x.to_string(),
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        ValueRef::Blob(b) => b.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

pub fn dump(db: &Path) -> Vec<String> {
    let conn = Connection::open(db).unwrap();
    let mut out = Vec::new();
    for (name, sql) in QUERIES {
        let mut stmt = conn.prepare(sql).unwrap();
        let columns = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let cells: Vec<String> = (0..columns)
                .map(|i| text(row.get_ref(i).unwrap()))
                .collect();
            out.push(format!("{name} | {}", cells.join(" | ")));
        }
    }
    out.sort();
    out
}

/// SQLite's own checks, and FTS5's with the comparison against the stored text.
pub fn assert_sound(db: &Path) {
    let conn = Connection::open(db).unwrap();
    let check: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    let orphans = conn
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap();
    assert!(!orphans, "rows without their parent");
    conn.execute(
        "INSERT INTO sections_fts(sections_fts, rank) VALUES('integrity-check', 1)",
        [],
    )
    .expect("the keyword index does not match the text");
}

/// Says which lines differ, not the whole index.
pub fn assert_same(got: &[String], wanted: &[String], context: &str) {
    let short = |lines: Vec<&String>| -> Vec<String> {
        lines
            .iter()
            .take(12)
            .map(|l| l.chars().take(200).collect())
            .collect()
    };
    let extra: Vec<&String> = got
        .iter()
        .filter(|l| wanted.binary_search(l).is_err())
        .collect();
    let missing: Vec<&String> = wanted
        .iter()
        .filter(|l| got.binary_search(l).is_err())
        .collect();
    assert!(
        got == wanted,
        "{context}: the index differs. {} lines too many: {:#?}\n{} lines missing: {:#?}",
        extra.len(),
        short(extra.clone()),
        missing.len(),
        short(missing.clone()),
    );
}
