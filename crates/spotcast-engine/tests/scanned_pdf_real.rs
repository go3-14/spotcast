//! Scanned PDF pages read with the installed OCR model, end to end, with the real PDF library
//! and the real render child. A PDF is made of eval scan pictures, embedded as they are. Each
//! page is found by a word of its ground truth, and the result must name the right page.
//! Ignored by default: it needs both the PDF library and the OCR model.
//!
//! `SPOTCAST_MODELS_DIR` is the models folder, with `pdfium` and `ppocr-v6-small` in it (see
//! `spotcast documents setup` and `spotcast ocr setup`). The scans are in `eval/data/ocr/scans`,
//! or in the folder named by `SPOTCAST_TEST_OCR`. Then run, on Linux,
//! `cargo test --release -p spotcast-engine --test scanned_pdf_real -- --ignored --nocapture`
#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Client, Home, wait_until};
use spotcast_engine::pdf::{Child, Limits};
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, SiglipTextSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_models::{ModelStore, OcrModel};
use spotcast_proto::{Body, ReplyBody};

/// Scans of the eval set used for the test, one page each.
const PAGES: usize = 3;

struct NoPhotos;

struct NoPhotoModel;

impl ImageModel for NoPhotoModel {
    fn embed(&mut self, _: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String> {
        Err("no photo model in this test".into())
    }
}

impl ImageModelSource for NoPhotos {
    fn installed(&self) -> bool {
        false
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        Ok(Box::new(NoPhotoModel))
    }
}

/// A word of the ground truth, long enough to be distinctive: the first one of 7 letters or more.
fn distinctive_word(truth: &str) -> Option<String> {
    truth
        .split(|c: char| !c.is_alphabetic())
        .find(|w| w.chars().count() >= 7)
        .map(|w| w.to_lowercase())
}

/// The scans and their ground truth, the first `PAGES` of the manifest.
fn scans(data: &Path) -> Vec<(PathBuf, String)> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(data.join("scans/manifest.json")).unwrap()).unwrap();
    manifest["pictures"]
        .as_array()
        .unwrap()
        .iter()
        .take(PAGES)
        .map(|p| {
            (
                data.join("scans").join(p["file"].as_str().unwrap()),
                p["truth"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// A PDF with one page per picture. Each JPEG is embedded as it is, with DCTDecode, and the
/// page is exactly the size of the picture in points, so the picture covers the page.
fn pdf_of_scans(pictures: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
    // Objects: 1 catalog, 2 page tree, then for each page a page, its content and its image.
    let mut objects: Vec<Vec<u8>> = vec![Vec::new(), Vec::new()];
    let mut kids = Vec::new();
    for (width, height, jpeg) in pictures {
        let image_id = objects.len() + 3;
        let content = format!("q {width} 0 0 {height} 0 0 cm /Im1 Do Q");
        let page_id = objects.len() + 1;
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
                 /Resources << /XObject << /Im1 {image_id} 0 R >> >> /Contents {} 0 R >>",
                objects.len() + 2
            )
            .into_bytes(),
        );
        objects.push(
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes(),
        );
        let mut image = format!(
            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpeg.len()
        )
        .into_bytes();
        image.extend_from_slice(jpeg);
        image.extend_from_slice(b"\nendstream");
        objects.push(image);
        kids.push(format!("{page_id} 0 R"));
    }
    objects[0] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pictures.len()
    )
    .into_bytes();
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

/// The JPEG's width and height, read by decoding it, which is what the reader does too.
fn jpeg_size(path: &Path) -> (u32, u32) {
    let img = spotcast_models::decode_photo(path).unwrap();
    img.dimensions()
}

fn rss_mb() -> f64 {
    let text = fs::read_to_string("/proc/self/status").unwrap();
    let kb: f64 = text
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    kb / 1024.0
}

/// The names and pages of the results for `query`, for the file `name` only.
fn pages_of(client: &mut Client, query: &str, name: &str) -> Vec<Option<u32>> {
    client
        .search(query)
        .into_iter()
        .filter(|item| item.name == name)
        .map(|item| item.page)
        .collect()
}

#[test]
#[ignore = "needs the PDF library and the OCR model"]
fn scanned_pages_are_searched_by_their_words_and_found_on_their_page() {
    let data = std::env::var_os("SPOTCAST_TEST_OCR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/data/ocr"));
    let models = std::env::var_os("SPOTCAST_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| data.join("models"));
    let store = ModelStore::at(&models);
    if store.installed_pdfium().is_none() || store.installed_ocr(OcrModel::PpOcrV6Small).is_none() {
        eprintln!("the PDF library or the OCR model is missing under {models:?}; nothing to do");
        return;
    }
    spotcast_platform::memory::return_freed_memory_to_system();

    let pictures = scans(&data);
    let mut pages = Vec::new();
    for (path, _) in &pictures {
        let (width, height) = jpeg_size(path);
        pages.push((width, height, fs::read(path).unwrap()));
    }
    let home = Home::new();
    let docs = home.docs();
    fs::create_dir_all(&docs).unwrap();
    fs::write(docs.join("scanned.pdf"), pdf_of_scans(&pages)).unwrap();

    let rss_before = rss_mb();
    let engine = Engine::start_with_pdf(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(models.clone()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(NoPhotos),
        Arc::new(QueryModel::new(
            Arc::new(SiglipTextSource::new(Some(models.clone()))),
            Duration::from_secs(600),
        )),
        spotcast_engine::apps::fixed_apps(Vec::new()),
        |db| {
            Arc::new(spotcast_core::text::TextHandler::new(db))
                as Arc<dyn spotcast_core::queue::JobHandler>
        },
        Child {
            exe: Some(PathBuf::from(env!("CARGO_BIN_EXE_spotcastd"))),
            limits: Limits::default(),
        },
    )
    .unwrap();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(1);
    let ReplyBody::Folder { folder } = client.ok(Body::SetFolder {
        path: docs.display().to_string(),
        read_images: true,
    }) else {
        panic!("set_folder did not reply with the folder");
    };
    assert!(folder.read_images);

    let started = Instant::now();
    wait_until(
        "the scanned pages to be read",
        Duration::from_secs(900),
        || {
            let s = client.status();
            s.image_text.waiting == 0
                && s.pdf.waiting == 0
                && s.running == 0
                && s.waiting + s.retrying == 0
        },
    );
    let read_for = started.elapsed();
    println!(
        "read {PAGES} scanned pages in {read_for:?}: {:.1} s per page; memory before {:.0} MB, \
         after {:.0} MB",
        read_for.as_secs_f64() / PAGES as f64,
        rss_before,
        rss_mb()
    );

    // Each page is found by a word of its own text, on its own page number.
    let mut right = 0;
    for (index, (_, truth)) in pictures.iter().enumerate() {
        let Some(word) = distinctive_word(truth) else {
            continue;
        };
        let found = pages_of(&mut client, &word, "scanned.pdf");
        let page = u32::try_from(index + 1).unwrap();
        if found.contains(&Some(page)) {
            right += 1;
        } else {
            println!("page {page} not found by {word:?}; found on {found:?}");
        }
    }
    println!("{right} of {PAGES} pages found on their own page number");
    assert!(
        right * 2 >= PAGES,
        "only {right} of {PAGES} pages were found on their page"
    );

    // Switched off: the text read from the scans is gone at once.
    let ReplyBody::Folder { folder } = client.ok(Body::SetFolder {
        path: docs.display().to_string(),
        read_images: false,
    }) else {
        panic!("set_folder did not reply with the folder");
    };
    assert!(!folder.read_images);
    if let Some(word) = pictures.first().and_then(|(_, t)| distinctive_word(t)) {
        assert!(
            pages_of(&mut client, &word, "scanned.pdf").is_empty(),
            "the scanned text is still found after switching off"
        );
    }
    engine.stop();
}
