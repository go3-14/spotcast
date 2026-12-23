//! Reading the text of PDFs through the real engine, with the real child program and, when
//! it is installed, the real pdfium library. The library is looked for in
//! `SPOTCAST_MODELS_DIR` only; without it, the tests that need it say they were skipped,
//! and fail instead when `SPOTCAST_REQUIRE_PDFIUM=1`.
#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::{Client, Home, WAIT, wait_until};
use rusqlite::Connection;
use spotcast_engine::pdf::{Child, Limits};
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, SiglipTextSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_models::ModelStore;
use spotcast_proto::{Body, PreviewContent, ReplyBody};

/// A page of a test PDF: lines of text, or one picture that covers the page.
enum Page<'a> {
    Text(&'a [&'a str]),
    Picture,
}

/// Writes a small PDF with Helvetica text and optional full-page pictures. Only the
/// standard font is used, so the file needs no fonts of its own.
fn pdf(pages: &[Page]) -> Vec<u8> {
    // Objects 1 and 2 are the catalog and the page tree; 3 is the font. They are filled in
    // at the end, when the page ids are known.
    let mut objects: Vec<Vec<u8>> = vec![
        Vec::new(),
        Vec::new(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    let mut page_ids = Vec::new();
    for page in pages {
        let (content, image) = match page {
            Page::Text(lines) => {
                let mut body = String::from("BT /F1 12 Tf 14 TL 72 720 Td ");
                for line in lines.iter() {
                    body.push_str(&format!("({}) Tj T* ", escape(line)));
                }
                body.push_str("ET");
                (body, None)
            }
            Page::Picture => (
                "q 612 0 0 792 0 0 cm /Im1 Do Q".to_string(),
                // Four pixels, hex-encoded so that the file stays plain text.
                Some(b"80 40 20 10 ff ff ff ff 00 00 00 00>".to_vec()),
            ),
        };
        objects.push(
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes(),
        );
        let content_id = objects.len();
        let image_ref = match image {
            Some(data) => {
                objects.push(
                    format!(
                        "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{}\nendstream",
                        data.len(),
                        String::from_utf8_lossy(&data)
                    )
                    .into_bytes(),
                );
                format!(" /XObject << /Im1 {} 0 R >>", objects.len())
            }
            None => String::new(),
        };
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >>{image_ref} >> /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        );
        page_ids.push(objects.len());
    }
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    objects[0] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    )
    .into_bytes();
    assemble(&objects)
}

/// The PDF text escape for the characters of a line. Non-ASCII letters are written in the
/// WinAnsi encoding, as octal escapes.
fn escape(line: &str) -> String {
    let mut out = String::new();
    for c in line.chars() {
        match c {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_ascii() => out.push(c),
            c => out.push_str(&format!("\\{:03o}", u32::from(c) as u8)),
        }
    }
    out
}

fn assemble(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// Three pages. The word "example" is split over a line end on page 2.
fn three_pages() -> Vec<u8> {
    pdf(&[
        Page::Text(&["Alpha document, first page."]),
        Page::Text(&["The exam-", "ple word and caf\u{e9} here."]),
        Page::Text(&["Third page closes the file."]),
    ])
}

/// The library directory, from `SPOTCAST_MODELS_DIR` only, if the library is installed.
fn real_library_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("SPOTCAST_MODELS_DIR").filter(|v| !v.is_empty())?;
    let store = ModelStore::at(&dir);
    store.installed_pdfium().map(|_| PathBuf::from(dir))
}

/// The models folder for a test that needs the library. None means skip, unless the
/// environment says the library must be there.
fn require_library(test: &str) -> Option<PathBuf> {
    let dir = real_library_dir();
    if dir.is_none() {
        if std::env::var("SPOTCAST_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("{test}: the PDF library is not installed under SPOTCAST_MODELS_DIR");
        }
        eprintln!("{test}: skipped, the PDF library is not installed under SPOTCAST_MODELS_DIR");
    }
    dir
}

struct Fake;

struct FakeModel;

impl ImageModel for FakeModel {
    fn embed(&mut self, _: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String> {
        Err("no photo model in these tests".into())
    }
}

impl ImageModelSource for Fake {
    fn installed(&self) -> bool {
        false
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        Ok(Box::new(FakeModel))
    }
}

/// Starts the engine with the real child program, and the library from `models`.
fn start(home: &Home, models: &Path, limits: Limits) -> Engine {
    let config = Config {
        data_dir: home.data(),
        socket_path: home.socket(),
        private_socket_dir: true,
        models_dir: Some(models.to_path_buf()),
        home_dir: None,
    };
    let text = Arc::new(SiglipTextSource::new(Some(models.to_path_buf())));
    let query = Arc::new(QueryModel::new(text, Duration::from_secs(600)));
    Engine::start_with_pdf(
        config,
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(Fake),
        query,
        spotcast_engine::apps::fixed_apps(Vec::new()),
        |db| {
            Arc::new(spotcast_core::text::TextHandler::new(db))
                as Arc<dyn spotcast_core::queue::JobHandler>
        },
        Child {
            exe: Some(PathBuf::from(env!("CARGO_BIN_EXE_spotcastd"))),
            limits,
        },
    )
    .unwrap()
}

fn write(folder: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    fs::create_dir_all(folder).unwrap();
    let path = folder.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

/// The rows of the search for `query` that name this file, with their page.
fn pages_found(client: &mut Client, query: &str, name: &str) -> Vec<Option<u32>> {
    client
        .search(query)
        .into_iter()
        .filter(|item| item.name == name)
        .map(|item| item.page)
        .collect()
}

/// Waits until the search for `query` finds the file, and returns its pages.
fn wait_for_pages(client: &mut Client, query: &str, name: &str) -> Vec<Option<u32>> {
    let start = std::time::Instant::now();
    loop {
        let found = pages_found(client, query, name);
        if !found.is_empty() {
            return found;
        }
        assert!(start.elapsed() < WAIT, "{query:?} never found {name}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn open_db(home: &Home) -> Connection {
    Connection::open(home.data().join("spotcast.db")).unwrap()
}

#[test]
fn a_word_split_over_a_line_end_is_found_on_its_page() {
    let Some(models) = require_library("a_word_split_over_a_line_end_is_found_on_its_page") else {
        return;
    };
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    write(&folder, "report.pdf", &three_pages());
    let engine = start(&home, &models, Limits::default());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);

    assert_eq!(
        wait_for_pages(&mut client, "example", "report.pdf"),
        [Some(2)]
    );
    // The accent is found without it, and the last page too.
    assert_eq!(pages_found(&mut client, "cafe", "report.pdf"), [Some(2)]);
    assert_eq!(pages_found(&mut client, "closes", "report.pdf"), [Some(3)]);
    assert_eq!(pages_found(&mut client, "alpha", "report.pdf"), [Some(1)]);
    engine.stop();
}

#[test]
fn a_preview_with_a_page_starts_at_that_page() {
    let Some(models) = require_library("a_preview_with_a_page_starts_at_that_page") else {
        return;
    };
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    write(&folder, "report.pdf", &three_pages());
    let engine = start(&home, &models, Limits::default());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);
    wait_for_pages(&mut client, "example", "report.pdf");
    let file_id = client.search("example")[0].id;
    let path = folder.join("report.pdf").display().to_string();

    let ask = |client: &mut Client, page: Option<u32>| match client.ok(Body::Preview {
        file_id,
        path: path.clone(),
        line: None,
        page,
        max_px: None,
    }) {
        ReplyBody::Preview { preview } => match preview.content {
            PreviewContent::Text {
                text, first_line, ..
            } => (text, first_line),
            other => panic!("not text: {other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let (text, first_line) = ask(&mut client, Some(2));
    assert!(text.starts_with("The example word"), "{text:?}");
    assert!(!text.contains("Alpha"), "page 1 is not shown: {text:?}");
    assert!(text.contains("Third page"), "later pages follow: {text:?}");
    assert_eq!(first_line, 1);
    let (whole, _) = ask(&mut client, None);
    assert!(whole.starts_with("Alpha document"), "{whole:?}");
    engine.stop();
}

#[test]
fn a_password_protected_pdf_is_refused_and_an_owner_password_only_one_is_read() {
    let Some(models) = require_library(
        "a_password_protected_pdf_is_refused_and_an_owner_password_only_one_is_read",
    ) else {
        return;
    };
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    // Made with qpdf 12 from an invented one-page text, with 256-bit keys:
    //   qpdf --encrypt userpw ownerpw 256 -- plain.pdf user_password.pdf
    //   qpdf --encrypt "" ownerpw 256 -- plain.pdf owner_password.pdf
    write(
        &folder,
        "locked.pdf",
        include_bytes!("data/user_password.pdf"),
    );
    write(
        &folder,
        "owner.pdf",
        include_bytes!("data/owner_password.pdf"),
    );
    let engine = start(&home, &models, Limits::default());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);

    wait_for_pages(&mut client, "kestrel", "owner.pdf");
    wait_until("the locked file has failed", WAIT, || {
        let ReplyBody::Failures { failures } = client.ok(Body::Failures { limit: 10 }) else {
            panic!("not failures");
        };
        failures.iter().any(|f| f.path.ends_with("locked.pdf"))
    });
    let ReplyBody::Failures { failures } = client.ok(Body::Failures { limit: 10 }) else {
        panic!("not failures");
    };
    let failure = failures
        .iter()
        .find(|f| f.path.ends_with("locked.pdf"))
        .unwrap();
    assert_eq!(failure.error, "the PDF is protected by a password");
    assert!(pages_found(&mut client, "kestrel", "locked.pdf").is_empty());
    engine.stop();
}

#[test]
fn a_damaged_pdf_fails_with_its_reason_and_a_file_that_is_not_a_pdf_too() {
    let Some(models) =
        require_library("a_damaged_pdf_fails_with_its_reason_and_a_file_that_is_not_a_pdf_too")
    else {
        return;
    };
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    write(&folder, "good.pdf", &three_pages());
    write(&folder, "fake.pdf", b"this is plain text, not a PDF at all");
    write(&folder, "cut.pdf", &three_pages()[..40]);
    let engine = start(&home, &models, Limits::default());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);
    wait_for_pages(&mut client, "example", "good.pdf");
    wait_until("the broken files have failed", WAIT, || {
        let ReplyBody::Failures { failures } = client.ok(Body::Failures { limit: 10 }) else {
            panic!("not failures");
        };
        failures.iter().any(|f| f.path.ends_with("fake.pdf"))
            && failures.iter().any(|f| f.path.ends_with("cut.pdf"))
    });
    let ReplyBody::Failures { failures } = client.ok(Body::Failures { limit: 10 }) else {
        panic!("not failures");
    };
    for name in ["fake.pdf", "cut.pdf"] {
        let failure = failures.iter().find(|f| f.path.ends_with(name)).unwrap();
        assert_eq!(
            failure.error, "the PDF is damaged and cannot be read",
            "{name}"
        );
        assert!(!failure.error.contains(name));
    }
    engine.stop();
}

#[test]
fn a_page_with_only_a_picture_is_listed_as_scanned() {
    let Some(models) = require_library("a_page_with_only_a_picture_is_listed_as_scanned") else {
        return;
    };
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    write(
        &folder,
        "scan.pdf",
        &pdf(&[Page::Text(&["Readable first page."]), Page::Picture]),
    );
    let engine = start(&home, &models, Limits::default());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);
    wait_for_pages(&mut client, "readable", "scan.pdf");
    let scanned: Vec<i64> = open_db(&home)
        .prepare("SELECT page FROM scanned_pages ORDER BY page")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(scanned, [2]);
    engine.stop();
}

#[test]
fn without_the_library_pdfs_wait_and_status_says_how_to_get_it() {
    // This one needs no library: the models folder is empty.
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    let empty_models = home.dir.path().join("models");
    fs::create_dir_all(&empty_models).unwrap();
    write(&folder, "report.pdf", &three_pages());
    let engine = start(&home, &empty_models, Limits::default());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);
    wait_until("the PDF is waiting", WAIT, || {
        client.status().pdf.waiting == 1
    });
    let status = client.status();
    assert_eq!(status.pdf.library, "missing");
    assert_eq!(
        status.waiting + status.retrying + status.running,
        0,
        "not work left"
    );
    assert!(pages_found(&mut client, "example", "report.pdf").is_empty());
    let queued: i64 = open_db(&home)
        .query_row(
            "SELECT count(*) FROM jobs WHERE kind = 'pdf' AND state = 'queued'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(queued, 1);
    engine.stop();
}

#[test]
fn a_pdf_waiting_for_the_library_runs_after_check_models() {
    let Some(models) = require_library("a_pdf_waiting_for_the_library_runs_after_check_models")
    else {
        return;
    };
    // The engine starts with no library, then the library is copied in and the models are
    // checked again, as `spotcast documents setup` does.
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    let empty_models = home.dir.path().join("models");
    fs::create_dir_all(&empty_models).unwrap();
    write(&folder, "report.pdf", &three_pages());
    let engine = start(&home, &empty_models, Limits::default());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);
    wait_until("the PDF is waiting", WAIT, || {
        client.status().pdf.waiting == 1
    });
    assert!(pages_found(&mut client, "example", "report.pdf").is_empty());

    let target = empty_models.join("pdfium");
    fs::create_dir_all(&target).unwrap();
    let source = models.join("pdfium");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
    }
    client.ok(Body::CheckModels);
    assert_eq!(
        wait_for_pages(&mut client, "example", "report.pdf"),
        [Some(2)]
    );
    assert_eq!(client.status().pdf.library, "ready");
    engine.stop();
}

#[test]
fn a_child_that_cannot_start_leaves_the_job_to_retry() {
    // Not the file's fault, so it is not failed.
    let Some(models) = require_library("a_child_that_cannot_start_leaves_the_job_to_retry") else {
        return;
    };
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    write(&folder, "report.pdf", &three_pages());
    let config = Config {
        data_dir: home.data(),
        socket_path: home.socket(),
        private_socket_dir: true,
        models_dir: Some(models.clone()),
        home_dir: None,
    };
    let text = Arc::new(SiglipTextSource::new(Some(models)));
    let query = Arc::new(QueryModel::new(text, Duration::from_secs(600)));
    let engine = Engine::start_with_pdf(
        config,
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(Fake),
        query,
        spotcast_engine::apps::fixed_apps(Vec::new()),
        |db| {
            Arc::new(spotcast_core::text::TextHandler::new(db))
                as Arc<dyn spotcast_core::queue::JobHandler>
        },
        Child {
            exe: Some(PathBuf::from("/nonexistent/spotcastd")),
            limits: Limits::default(),
        },
    )
    .unwrap();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);
    wait_until("the job is retried, not failed", WAIT, || {
        let ReplyBody::Status(status) = client.ok(Body::Status) else {
            panic!("not status");
        };
        status.retrying >= 1 && status.failed == 0
    });
    engine.stop();
}

/// Copies a folder and everything in it. Used for the library's folder alone in a test.
fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Scanned pages wait for the OCR reader while the folder has the switch on. They depend on the
/// contents setting only: photos off keeps them waiting and the reader problem shown, contents
/// off takes them away.
#[test]
fn scanned_pages_wait_for_the_reader_and_follow_contents_not_photos() {
    let Some(models) =
        require_library("scanned_pages_wait_for_the_reader_and_follow_contents_not_photos")
    else {
        return;
    };
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    write(
        &folder,
        "scan.pdf",
        &pdf(&[Page::Text(&["Readable first page."]), Page::Picture]),
    );
    // A models folder with the library only, so the OCR reader is missing.
    let library_only = home.dir.path().join("models");
    copy_dir(&models.join("pdfium"), &library_only.join("pdfium"));
    let engine = start(&home, &library_only, Limits::default());
    let mut client = Client::connect(&home.socket());
    client.add_folder(&folder);
    wait_for_pages(&mut client, "readable", "scan.pdf");
    client.ok(Body::SetFolder {
        path: folder.display().to_string(),
        read_images: true,
    });
    let hint = |problems: &[String]| problems.iter().any(|p| p.contains("spotcast ocr setup"));
    wait_until("the scanned page to wait for the reader", WAIT, || {
        client.status().image_text.waiting == 1
    });
    let status = client.status();
    assert_eq!(status.image_text.model, "missing");
    assert!(hint(&status.problems), "{:?}", status.problems);
    assert!(
        status
            .problems
            .iter()
            .any(|p| p.contains("pictures and scans")),
        "{:?}",
        status.problems
    );

    // Photos off: the scanned page still waits, and the reader is still needed.
    client.ok(Body::ChangeSettings {
        contents: None,
        photos: Some(false),
        battery: None,
        excluded: None,
        max_index_mb: None,
    });
    let status = client.status();
    assert_eq!(status.image_text.waiting, 1, "scans need only the contents");
    assert!(hint(&status.problems), "{:?}", status.problems);

    // Contents off: the scanned page is switched off, so nothing is waiting or a problem.
    client.ok(Body::ChangeSettings {
        contents: Some(false),
        photos: None,
        battery: None,
        excluded: None,
        max_index_mb: None,
    });
    wait_until("the scanned page to be switched off", WAIT, || {
        let s = client.status();
        s.image_text.waiting == 0 && !hint(&s.problems)
    });
    engine.stop();
}

#[test]
fn stopping_the_engine_does_not_wait_for_a_slow_reader() {
    use std::os::unix::fs::PermissionsExt;
    let Some(models) = require_library("stopping_the_engine_does_not_wait_for_a_slow_reader")
    else {
        return;
    };
    let home = Home::new();
    let folder = home.dir.path().join("docs");
    write(&folder, "a.pdf", &three_pages());
    let started = home.dir.path().join("started");
    let script = home.dir.path().join("slow.sh");
    let body = format!("#!/bin/sh\n: > {}\nexec sleep 60\n", started.display());
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let config = Config {
        data_dir: home.data(),
        socket_path: home.socket(),
        private_socket_dir: true,
        models_dir: Some(models.clone()),
        home_dir: None,
    };
    let text = Arc::new(SiglipTextSource::new(Some(models)));
    let query = Arc::new(QueryModel::new(text, Duration::from_secs(600)));
    let engine = Engine::start_with_pdf(
        config,
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(Fake),
        query,
        spotcast_engine::apps::fixed_apps(Vec::new()),
        |db| {
            Arc::new(spotcast_core::text::TextHandler::new(db))
                as Arc<dyn spotcast_core::queue::JobHandler>
        },
        Child {
            exe: Some(script),
            limits: Limits::default(),
        },
    )
    .unwrap();
    Client::connect(&home.socket()).add_folder(&folder);
    wait_until("the reader is running", WAIT, || started.exists());
    let asked = std::time::Instant::now();
    engine.stop();
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );
    let attempts: i64 = open_db(&home)
        .query_row("SELECT attempts FROM jobs WHERE kind = 'pdf'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(attempts, 0);
}
