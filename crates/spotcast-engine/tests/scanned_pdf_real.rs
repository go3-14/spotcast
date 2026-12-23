//! Scanned PDF pages read with the installed OCR model, end to end, with the real PDF library
//! and the real render child. A 12-page PDF mixes six pages of eval scans, embedded as raw RGB,
//! with six pages of real text. One scan page is turned with /Rotate 90 and must read upright.
//! Ignored by default: it needs both the PDF library and the OCR model, and takes minutes.
//!
//! `SPOTCAST_MODELS_DIR` is the models folder, with `pdfium` and `ppocr-v6-small` in it (see
//! `spotcast documents setup` and `spotcast ocr setup`). The scans are in `eval/data/ocr/scans`,
//! or in the folder named by `SPOTCAST_TEST_OCR`. The rendered page is saved as a PNG next to
//! them. Then run, on Linux, `cargo test --release -p spotcast-engine --test scanned_pdf_real
//! -- --ignored --nocapture`.
#![cfg(unix)]

mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Client, Home, wait_until};
use rusqlite::Connection;
use spotcast_engine::pdf::render::render_page;
use spotcast_engine::pdf::{Child, Limits};
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::query_model::{QueryModel, SiglipTextSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_models::{ModelStore, OcrModel, OcrReader, RgbImage, decode_photo};
use spotcast_proto::{Body, ReplyBody};

/// Pages of the PDF, and which of them are scans. Page 4 is a scan with /Rotate 90.
const PAGES: u32 = 12;
const SCAN_PAGES: [u32; 6] = [1, 2, 4, 6, 7, 9];
const ROTATED_PAGE: u32 = 4;
/// One word per text page, in page order of the text pages 3, 5, 8, 10, 11 and 12.
const TEXT_PAGES: [(u32, &str); 6] = [
    (3, "lanternfold"),
    (5, "quillmarsh"),
    (8, "obsidianrail"),
    (10, "paperkestrel"),
    (11, "velvetnumber"),
    (12, "harbourglass"),
];
const WAIT: Duration = Duration::from_secs(900);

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

/// The first `SCAN_PAGES.len()` scans of the manifest, with their ground truth, and a word of
/// each. The word is one that no other of these scans has, so a search must find it on one page.
fn scans(data: &Path) -> Vec<(PathBuf, String, String)> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(data.join("scans/manifest.json")).unwrap()).unwrap();
    let picked: Vec<(PathBuf, String)> = manifest["pictures"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| {
            let truth = p["truth"].as_str()?.to_string();
            Some((data.join("scans").join(p["file"].as_str()?), truth))
        })
        .take(SCAN_PAGES.len())
        .collect();
    let words_of = |truth: &str| -> Vec<String> {
        truth
            .split(|c: char| !c.is_alphabetic())
            .filter(|w| w.chars().count() >= 7)
            .map(str::to_lowercase)
            .collect()
    };
    picked
        .iter()
        .enumerate()
        .map(|(i, (path, truth))| {
            let word = words_of(truth)
                .into_iter()
                .find(|w| {
                    picked
                        .iter()
                        .enumerate()
                        .all(|(j, (_, other))| j == i || !words_of(other).contains(w))
                })
                .unwrap_or_else(|| panic!("no word of {path:?} is unique among the scans"));
            (path.clone(), truth.clone(), word)
        })
        .collect()
}

/// One page of the test PDF. A scan's pixels are stored as they are, as RGB without a filter.
enum Page {
    /// Stored width and height, and the stored RGB pixels, which is the page as displayed when
    /// `rotated` is false, or the page turned counter-clockwise when `rotated` is true.
    Scan {
        width: u32,
        height: u32,
        rgb: Vec<u8>,
        rotated: bool,
    },
    Text(&'static str),
}

fn stream(content: &[u8]) -> Vec<u8> {
    let mut out = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    out.extend_from_slice(content);
    out.extend_from_slice(b"\nendstream");
    out
}

/// A PDF with one page per entry. Objects: 1 catalog, 2 page tree, 3 font (Helvetica), then
/// for each page its page, its content and, for a scan, its image.
fn pdf(pages: &[Page]) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = vec![Vec::new(); 3];
    objects[2] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec();
    let mut kids = Vec::new();
    for page in pages {
        let page_id = objects.len() + 1;
        kids.push(format!("{page_id} 0 R"));
        match page {
            Page::Scan {
                width,
                height,
                rgb,
                rotated,
            } => {
                let turn = if *rotated { " /Rotate 90" } else { "" };
                objects.push(
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}]{turn} \
                         /Resources << /XObject << /Im1 {} 0 R >> >> /Contents {} 0 R >>",
                        page_id + 2,
                        page_id + 1
                    )
                    .into_bytes(),
                );
                objects.push(stream(
                    format!("q {width} 0 0 {height} 0 0 cm /Im1 Do Q").as_bytes(),
                ));
                let mut image = format!(
                    "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
                     /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
                    rgb.len()
                )
                .into_bytes();
                image.extend_from_slice(rgb);
                image.extend_from_slice(b"\nendstream");
                objects.push(image);
            }
            Page::Text(word) => {
                objects.push(
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                         /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                        page_id + 1
                    )
                    .into_bytes(),
                );
                let text = format!("BT /F1 24 Tf 72 700 Td (The word {word} is here.) Tj ET");
                objects.push(stream(text.as_bytes()));
            }
        }
    }
    objects[0] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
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

/// The picture turned 90 degrees counter-clockwise: the top-right pixel goes to the top-left.
/// Shown with /Rotate 90 it is upright again.
fn turned_ccw(img: &RgbImage) -> (u32, u32, Vec<u8>) {
    let (w, h) = img.dimensions();
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..w {
        for x in 0..h {
            rgb.extend_from_slice(&img.get_pixel(w - 1 - y, x).0);
        }
    }
    (h, w, rgb)
}

fn scan_page(path: &Path, rotated: bool) -> Page {
    let img = decode_photo(path).unwrap().image;
    let (width, height, rgb) = if rotated {
        turned_ccw(&img)
    } else {
        let (w, h) = img.dimensions();
        (w, h, img.as_raw().clone())
    };
    Page::Scan {
        width,
        height,
        rgb,
        rotated,
    }
}

/// A value from a `/proc` status file, in KB, such as `VmHWM`.
fn proc_kb(file: &str, key: &str) -> Option<f64> {
    fs::read_to_string(file)
        .ok()?
        .lines()
        .find(|l| l.starts_with(key))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn rss_mb() -> f64 {
    proc_kb("/proc/self/status", "VmRSS:").unwrap_or(0.0) / 1024.0
}

/// Starts the engine on the home folder, with the models folder and the real render child.
fn start(home: &Home, models: &Path) -> Engine {
    Engine::start_with_pdf(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(models.to_path_buf()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(NoPhotos),
        Arc::new(QueryModel::new(
            Arc::new(SiglipTextSource::new(Some(models.to_path_buf()))),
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
    .unwrap()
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

/// Renders one page in a child of its own, as the engine does, and returns the most memory the
/// child reached in MB. It is sampled from the child's status file every 2 ms, so a spike
/// shorter than that, at the very end, can be missed.
fn child_peak_mb(exe: &Path, library: &Path, pdf_path: &Path, page: u32) -> f64 {
    let mut child = Command::new(exe)
        .arg("--render-pdf-page")
        .arg(library)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    writeln!(
        child.stdin.take().unwrap(),
        "{page}\n{}",
        pdf_path.display()
    )
    .unwrap();
    let status_file = format!("/proc/{pid}/status");
    let mut peak = 0.0_f64;
    while child.try_wait().unwrap().is_none() {
        if let Some(kb) = proc_kb(&status_file, "VmHWM:") {
            peak = peak.max(kb / 1024.0);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    peak
}

fn open_db(home: &Home) -> Connection {
    Connection::open(home.data().join("spotcast.db")).unwrap()
}

/// The section ids of the OCR text of each page that is read, so a re-read can be seen.
fn ocr_sections(conn: &Connection) -> Vec<(i64, i64)> {
    conn.prepare("SELECT page, id FROM sections WHERE ocr = 1 ORDER BY page, id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn pages_read(conn: &Connection) -> Vec<i64> {
    conn.prepare("SELECT page FROM scanned_pages WHERE engine IS NOT NULL ORDER BY page")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The data folder, the models folder and the PDF library, or None to skip. The OCR model is
/// checked by each test that reads. `SPOTCAST_REQUIRE_PDFIUM=1` makes a missing library a failure.
fn setup() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let data = std::env::var_os("SPOTCAST_TEST_OCR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/data/ocr"));
    let models = std::env::var_os("SPOTCAST_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| data.join("models"));
    let store = ModelStore::at(&models);
    let Some(library) = store.installed_pdfium() else {
        assert!(
            std::env::var("SPOTCAST_REQUIRE_PDFIUM").as_deref() != Ok("1"),
            "the PDF library is missing under {models:?}"
        );
        eprintln!("the PDF library is missing under {models:?}; nothing to do");
        return None;
    };
    Some((data, models, library))
}

/// Writes the mixed PDF into `docs` and returns its path. The scans are decoded here and
/// dropped before this returns.
fn write_mixed_pdf(scan_files: &[(PathBuf, String, String)], docs: &Path) -> PathBuf {
    let mut pages = Vec::new();
    let mut scan_index = 0;
    let mut text_index = 0;
    for number in 1..=PAGES {
        if SCAN_PAGES.contains(&number) {
            pages.push(scan_page(&scan_files[scan_index].0, number == ROTATED_PAGE));
            scan_index += 1;
        } else {
            pages.push(Page::Text(TEXT_PAGES[text_index].1));
            text_index += 1;
        }
    }
    fs::create_dir_all(docs).unwrap();
    let path = docs.join("mixed.pdf");
    fs::write(&path, pdf(&pages)).unwrap();
    path
}

/// Renders the scan pages and reads them with the OCR reader alone, with no engine in the process.
/// It prints seconds per page for each step, the child's peak memory, and saves the rotated page.
#[test]
#[ignore = "needs the PDF library and the OCR model; run alone"]
fn direct_render_and_read_timings_of_a_mixed_pdf() {
    let Some((data, models, library)) = setup() else {
        return;
    };
    let store = ModelStore::at(&models);
    let Some(ocr_files) = store.installed_ocr(OcrModel::PpOcrV6Small) else {
        eprintln!("the OCR model is missing under {models:?}; nothing to do");
        return;
    };
    // As spotcastd does.
    spotcast_platform::memory::return_freed_memory_to_system();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_spotcastd"));
    let scan_files = scans(&data);
    assert_eq!(
        scan_files.len(),
        SCAN_PAGES.len(),
        "the manifest has too few scans"
    );
    let home = Home::new();
    let pdf_path = write_mixed_pdf(&scan_files, &home.docs());

    let mut direct = Vec::new();
    let mut render_s = Vec::new();
    let mut child_mb = 0.0_f64;
    for &page in &SCAN_PAGES {
        let started = Instant::now();
        let img = render_page(&exe, &library, &pdf_path, page, Duration::from_secs(30))
            .unwrap_or_else(|e| panic!("page {page} did not render: {e:?}"));
        render_s.push(started.elapsed().as_secs_f64());
        if page == ROTATED_PAGE {
            let png = data.join("rendered-page-04.png");
            img.save(&png).unwrap();
            println!("saved the rendered rotated page to {}", png.display());
        }
        direct.push((page, img));
        child_mb = child_mb.max(child_peak_mb(&exe, &library, &pdf_path, page));
    }
    let started = Instant::now();
    let mut reader = OcrReader::load(&ocr_files, 4).unwrap();
    let load_s = started.elapsed().as_secs_f64();
    let mut read_s = Vec::new();
    let mut found = 0;
    for ((page, img), (_, _, word)) in direct.iter().zip(scan_files.iter()) {
        let started = Instant::now();
        let text = reader.read(img).unwrap();
        read_s.push(started.elapsed().as_secs_f64());
        let hit = text.to_lowercase().contains(word.as_str());
        found += usize::from(hit);
        println!(
            "direct OCR of page {page}: word {word:?} {}",
            if hit { "found" } else { "NOT found" }
        );
    }
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    println!(
        "render {:.2} s per page, reader {:.2} s per page (load {:.2} s); child peak {:.0} MB",
        mean(&render_s),
        mean(&read_s),
        load_s,
        child_mb
    );
    assert_eq!(
        found,
        SCAN_PAGES.len(),
        "some scan pages were not read correctly"
    );
}

/// The engine reads the mixed PDF: it stops mid-way and restarts, and the pages read before are
/// not read again. Each scan is found on its page, the text pages are not read by OCR, and
/// switching off removes the scans' text. The memory peak is printed, and after the reader is
/// unloaded it must be under 150 MB on glibc.
#[test]
#[ignore = "needs the PDF library and the OCR model; run alone, takes minutes"]
fn engine_reads_a_mixed_pdf_across_a_restart_and_finds_each_page() {
    let Some((data, models, _library)) = setup() else {
        return;
    };
    let store = ModelStore::at(&models);
    if store.installed_ocr(OcrModel::PpOcrV6Small).is_none() {
        eprintln!("the OCR model is missing under {models:?}; nothing to do");
        return;
    }
    // As spotcastd does.
    spotcast_platform::memory::return_freed_memory_to_system();
    let scan_files = scans(&data);
    assert_eq!(
        scan_files.len(),
        SCAN_PAGES.len(),
        "the manifest has too few scans"
    );
    let home = Home::new();
    let docs = home.docs();
    write_mixed_pdf(&scan_files, &docs);

    // Memory is measured from here, for the engine alone.
    fs::write("/proc/self/clear_refs", "5").ok();
    let rss_before = rss_mb();
    let started = Instant::now();
    let engine = start(&home, &models);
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

    // Stop in the middle: some scan pages read, not all.
    let conn = open_db(&home);
    wait_until("a few scanned pages to be read", WAIT, || {
        pages_read(&conn).len() >= 2
    });
    engine.stop();
    drop(client);
    let before_restart = pages_read(&conn);
    let sections_before = ocr_sections(&conn);
    assert!(
        before_restart.len() < SCAN_PAGES.len(),
        "all scan pages were read before the stop, so the restart is not tested"
    );
    println!(
        "stopped with {} of {} scan pages read",
        before_restart.len(),
        SCAN_PAGES.len()
    );

    // Restart: the rest is read, and the pages read before are not read again.
    let engine = start(&home, &models);
    let mut client = Client::connect(&home.socket());
    wait_until(
        "the scanned pages to be read after the restart",
        WAIT,
        || {
            let s = client.status();
            let left: i64 = conn
                .query_row(
                    "SELECT count(*) FROM scanned_pages WHERE engine IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            left == 0 && s.image_text.waiting == 0 && s.running == 0 && s.waiting + s.retrying == 0
        },
    );
    let read_for = started.elapsed();
    let sections_after = ocr_sections(&conn);
    for (page, id) in &sections_before {
        assert!(
            sections_after.contains(&(*page, *id)),
            "page {page} was read again after the restart"
        );
    }
    println!(
        "{} scan pages read by the engine in {:.1} s in all, {:.2} s per page, with the restart",
        SCAN_PAGES.len(),
        read_for.as_secs_f64(),
        read_for.as_secs_f64() / SCAN_PAGES.len() as f64
    );
    let peak = proc_kb("/proc/self/status", "VmHWM:").unwrap_or(0.0) / 1024.0;
    println!("engine memory: before {rss_before:.0} MB, peak {peak:.0} MB");

    // Only the scans have OCR text; the text pages were never read by OCR.
    let scanned: Vec<i64> = conn
        .prepare("SELECT page FROM scanned_pages ORDER BY page")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let expected: Vec<i64> = SCAN_PAGES.iter().map(|&p| i64::from(p)).collect();
    assert_eq!(scanned, expected, "only the scanned pages are read by OCR");
    let ocr_pages: Vec<i64> = sections_after.iter().map(|(p, _)| *p).collect();
    for (page, _) in TEXT_PAGES {
        assert!(
            !ocr_pages.contains(&i64::from(page)),
            "text page {page} was read by OCR"
        );
    }

    // Each scan is found by its word on its own page, the rotated one included.
    let mut right = 0;
    for (&page, (_, _, word)) in SCAN_PAGES.iter().zip(scan_files.iter()) {
        let found = pages_of(&mut client, word, "mixed.pdf");
        if found == [Some(page)] {
            right += 1;
        } else {
            println!("scan page {page} not found by {word:?}; found on {found:?}");
        }
    }
    println!(
        "{right} of {} scan pages found on their own page",
        SCAN_PAGES.len()
    );
    assert_eq!(
        right,
        SCAN_PAGES.len(),
        "some scan pages were not found on their page"
    );
    for (page, word) in TEXT_PAGES {
        assert_eq!(
            pages_of(&mut client, word, "mixed.pdf"),
            vec![Some(page)],
            "text page {page} is not found by its own word"
        );
    }

    // Switched off: the scans' text is gone at once, and the text pages keep theirs.
    let ReplyBody::Folder { folder } = client.ok(Body::SetFolder {
        path: docs.display().to_string(),
        read_images: false,
    }) else {
        panic!("set_folder did not reply with the folder");
    };
    assert!(!folder.read_images);
    for (_, _, word) in &scan_files {
        assert!(
            pages_of(&mut client, word, "mixed.pdf").is_empty(),
            "{word} is still found"
        );
    }
    assert_eq!(
        pages_of(&mut client, TEXT_PAGES[0].1, "mixed.pdf"),
        vec![Some(TEXT_PAGES[0].0)]
    );
    engine.stop();

    // The reader is unloaded a minute after its last read; memory is measured after that.
    std::thread::sleep(Duration::from_secs(70));
    let rss_unloaded = rss_mb();
    println!("engine memory after the reader was unloaded: {rss_unloaded:.0} MB");
    if cfg!(target_env = "gnu") {
        assert!(
            rss_unloaded < 150.0,
            "{rss_unloaded:.0} MB left after unloading"
        );
    }
}
