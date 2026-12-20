//! DOCX and PPTX files through the real queue: what is stored, what is searched, and what
//! happens to the old text when a file can no longer be read.

mod queue_common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64};

use queue_common::{FakeClock, FakePower, START};
use spotcast_core::keywords::{KeywordHit, search};
use spotcast_core::queue::{JobHandler, Step};
use spotcast_core::text::TextHandler;
use spotcast_core::{Database, JobKind, Queue};

const WORD_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const PRES_NS: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const DRAW_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PKG_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

struct World {
    dir: tempfile::TempDir,
    db: Arc<Database>,
    clock: Arc<FakeClock>,
    queue: Queue,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    fs::create_dir(dir.path().join("content")).unwrap();
    let path = dir.path().join("content").display().to_string();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO folders (path, added_at) VALUES (?1, 0)",
            [path],
        )?;
        Ok(())
    })
    .unwrap();
    let clock = Arc::new(FakeClock(AtomicI64::new(START)));
    let handlers: Vec<Arc<dyn JobHandler>> = vec![Arc::new(TextHandler::new(db.clone()))];
    let queue = Queue::new(
        db.clone(),
        handlers,
        Arc::new(FakePower(AtomicBool::new(false))),
        clock.clone(),
    )
    .unwrap();
    World {
        dir,
        db,
        clock,
        queue,
    }
}

impl World {
    /// Writes a file, indexes it as a document of the given kind and queues its text.
    fn add(&self, name: &str, kind: &str, bytes: &[u8]) -> (i64, PathBuf) {
        let path = self.dir.path().join("content").join(name);
        fs::write(&path, bytes).unwrap();
        let id = self.index(name, kind, bytes.len() as i64);
        (id, path)
    }

    fn index(&self, name: &str, kind: &str, size: i64) -> i64 {
        let path = self
            .dir
            .path()
            .join("content")
            .join(name)
            .display()
            .to_string();
        let name = name.to_string();
        let kind = kind.to_string();
        self.db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (1, ?1, ?2, ?3, ?4, 1)",
                    (path, name, kind, size),
                )?;
                let id = tx.last_insert_rowid();
                spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0)?;
                Ok(id)
            })
            .unwrap()
    }

    fn requeue(&self, id: i64) {
        self.db
            .write(|tx| spotcast_core::jobs::enqueue(tx, id, JobKind::Text, 0))
            .unwrap();
    }

    /// Runs the queue until nothing is due.
    fn run(&self) {
        for _ in 0..1000 {
            self.clock.advance(1000);
            if let Step::Idle { next_due: None } = self.queue.run_once().unwrap() {
                return;
            }
        }
        panic!("the queue never became idle");
    }

    /// (heading, text) of the stored sections of a file, in order.
    fn sections(&self, id: i64) -> Vec<(Option<String>, String)> {
        let conn = self.db.reader().unwrap();
        let mut stmt = conn
            .prepare("SELECT heading, text FROM sections WHERE file_id = ?1 ORDER BY ord")
            .unwrap();
        stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn job_state(&self, id: i64) -> Option<(String, Option<String>)> {
        let conn = self.db.reader().unwrap();
        let mut stmt = conn
            .prepare("SELECT state, last_error FROM jobs WHERE file_id = ?1")
            .unwrap();
        stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .next()
            .map(Result::unwrap)
    }

    fn hash_of(&self, id: i64) -> Option<Vec<u8>> {
        let conn = self.db.reader().unwrap();
        conn.query_row("SELECT content_hash FROM files WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn find(&self, query: &str) -> Vec<KeywordHit> {
        let conn = self.db.reader().unwrap();
        search(&conn, query, 50, None).unwrap()
    }
}

/// A zip archive of the given parts, with deflate.
fn zip(parts: &[(&str, String)]) -> Vec<u8> {
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, body) in parts {
        out.start_file(*name, options).unwrap();
        out.write_all(body.as_bytes()).unwrap();
    }
    out.finish().unwrap().into_inner()
}

fn root(target: &str) -> String {
    format!(
        r#"<?xml version="1.0"?><Relationships xmlns="{PKG_NS}"><Relationship Id="rId1" Type="{REL_NS}/officeDocument" Target="{target}"/></Relationships>"#
    )
}

fn docx_bytes(paragraphs: &[(Option<&str>, &str)]) -> Vec<u8> {
    let body: String = paragraphs
        .iter()
        .map(|(style, text)| {
            let props = style.map_or(String::new(), |s| {
                format!(r#"<w:pPr><w:pStyle w:val="{s}"/></w:pPr>"#)
            });
            format!(r#"<w:p>{props}<w:r><w:t>{text}</w:t></w:r></w:p>"#)
        })
        .collect();
    let document = format!(
        r#"<?xml version="1.0"?><w:document xmlns:w="{WORD_NS}"><w:body>{body}</w:body></w:document>"#
    );
    let styles = format!(
        r#"<?xml version="1.0"?><w:styles xmlns:w="{WORD_NS}"><w:style w:styleId="Heading1"><w:name w:val="heading 1"/></w:style></w:styles>"#
    );
    let rels = format!(
        r#"<?xml version="1.0"?><Relationships xmlns="{PKG_NS}"><Relationship Id="rId1" Type="{REL_NS}/styles" Target="styles.xml"/></Relationships>"#
    );
    zip(&[
        ("_rels/.rels", root("word/document.xml")),
        ("word/document.xml", document),
        ("word/styles.xml", styles),
        ("word/_rels/document.xml.rels", rels),
    ])
}

/// A deck with three slides. Slide 2 is the second one in the presentation, and its file
/// has the name `slide9.xml`, so the numbers must come from the presentation.
fn pptx_bytes() -> Vec<u8> {
    let presentation = format!(
        r#"<?xml version="1.0"?><p:presentation xmlns:p="{PRES_NS}" xmlns:r="{REL_NS}"><p:sldIdLst><p:sldId id="256" r:id="rId3"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="rId4"/></p:sldIdLst></p:presentation>"#
    );
    let pres_rels = format!(
        r#"<?xml version="1.0"?><Relationships xmlns="{PKG_NS}"><Relationship Id="rId2" Type="{REL_NS}/slide" Target="slides/slide9.xml"/><Relationship Id="rId3" Type="{REL_NS}/slide" Target="slides/slide1.xml"/><Relationship Id="rId4" Type="{REL_NS}/slide" Target="slides/slide2.xml"/></Relationships>"#
    );
    let slide = |title: &str, body: &str| {
        format!(
            r#"<?xml version="1.0"?><p:sld xmlns:a="{DRAW_NS}" xmlns:p="{PRES_NS}"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="t"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="b"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{body}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
        )
    };
    zip(&[
        ("_rels/.rels", root("ppt/presentation.xml")),
        ("ppt/presentation.xml", presentation),
        ("ppt/_rels/presentation.xml.rels", pres_rels),
        ("ppt/slides/slide1.xml", slide("Intro", "welcome text")),
        (
            "ppt/slides/slide9.xml",
            slide("Budget", "the quarterly figures"),
        ),
        ("ppt/slides/slide2.xml", slide("Plan", "next steps")),
    ])
}

#[test]
fn a_deck_is_indexed_by_slide_and_search_gives_the_slide_number_and_title() {
    let world = world();
    let (id, _) = world.add("deck.pptx", "presentation", &pptx_bytes());
    world.run();
    let sections = world.sections(id);
    assert_eq!(sections.len(), 3);
    assert_eq!(sections[0].0.as_deref(), Some("Intro"));
    let hits = world.find("quarterly figures");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].page, Some(2));
    assert_eq!(hits[0].heading.as_deref(), Some("Budget"));
    assert!(hits[0].snippet.contains("quarterly"));
}

#[test]
fn a_document_is_indexed_by_heading_and_search_gives_the_heading() {
    let world = world();
    let bytes = docx_bytes(&[
        (None, "Opening words"),
        (Some("Heading1"), "Results"),
        (None, "The figures rose sharply"),
    ]);
    let (id, _) = world.add("report.docx", "document", &bytes);
    world.run();
    assert_eq!(world.sections(id).len(), 2);
    let hits = world.find("figures rose");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].heading.as_deref(), Some("Results"));
    assert_eq!(hits[0].page, None);
    assert!(world.find("opening").iter().all(|h| h.heading.is_none()));
}

#[test]
fn a_file_that_breaks_loses_its_old_text_and_its_job_fails_without_the_name() {
    let world = world();
    let (id, path) = world.add(
        "report.docx",
        "document",
        &docx_bytes(&[(None, "findable words")]),
    );
    world.run();
    assert_eq!(world.find("findable").len(), 1);
    assert!(world.hash_of(id).is_some());

    let encrypted = {
        let mut bytes = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        bytes.extend(vec![0u8; 256]);
        bytes
    };
    fs::write(&path, &encrypted).unwrap();
    world.requeue(id);
    world.run();
    assert!(world.sections(id).is_empty());
    assert!(world.find("findable").is_empty());
    assert!(world.hash_of(id).is_none());
    let (state, error) = world.job_state(id).expect("the job is kept");
    assert_eq!(state, "failed");
    let error = error.unwrap_or_default();
    assert!(error.contains("protected by a password"), "{error}");
    assert!(!error.contains("report.docx"));
}

#[test]
fn a_docx_that_is_really_text_fails_permanently() {
    let world = world();
    let (id, _) = world.add("fake.docx", "document", b"just some plain words in a file");
    world.run();
    assert!(world.sections(id).is_empty());
    let (state, error) = world.job_state(id).expect("the job is kept");
    assert_eq!(state, "failed");
    assert!(error.unwrap_or_default().contains("damaged"));
}

#[test]
fn a_document_that_is_read_again_unchanged_keeps_its_sections() {
    let world = world();
    let (id, _) = world.add("deck.pptx", "presentation", &pptx_bytes());
    world.run();
    let first = world.sections(id);
    let hash = world.hash_of(id);
    world.requeue(id);
    world.run();
    assert_eq!(world.sections(id), first);
    assert_eq!(world.hash_of(id), hash);
}
