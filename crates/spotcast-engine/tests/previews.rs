//! Previews and thumbnails from the index, with the real engine over its socket and a fake
//! photo model.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use base64::Engine as _;
use common::{Client, Home, WAIT, wait_until};
use spotcast_engine::photos::{ImageModel, ImageModelSource};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_models::image::codecs::jpeg::JpegEncoder;
use spotcast_models::image::{
    DynamicImage, ExtendedColorType, ImageEncoder, ImageFormat, Rgb, RgbImage, load_from_memory,
};
use spotcast_proto::{Body, Preview, PreviewContent, ReplyBody, ResultItem, error_code};

/// Every name in these tests starts with this, so that one search finds them all.
const TOKEN: &str = "zebra";
const REASON_GONE: &str = "This file is no longer on disk.";
const REASON_NEVER: &str = "The contents of this file are never read.";
const REASON_NO_PREVIEW: &str = "No preview for this kind of file.";
const REASON_CANNOT_SHOW: &str = "This photo cannot be shown.";

/// Embeds every picture as a fixed vector. Photos are indexed with thumbnails, as in
/// production, and the model needs no files.
struct Fake;

struct FakeModel;

impl ImageModel for FakeModel {
    fn embed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Vec<f32>>, String> {
        Ok(inputs.iter().map(|i| vec![1.0, i[0] + 2.0, 0.5]).collect())
    }
}

impl ImageModelSource for Fake {
    fn installed(&self) -> bool {
        true
    }

    fn load(&self) -> Result<Box<dyn ImageModel>, String> {
        Ok(Box::new(FakeModel))
    }
}

fn start(home: &Home) -> Engine {
    Engine::start_with_models(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(home.models()),
            home_dir: None,
        },
        ShutdownHandle::new(),
        Box::new(spotcast_core::watch::system_backend),
        Arc::new(Fake),
        spotcast_engine::apps::fixed_apps(Vec::new()),
    )
    .unwrap()
}

fn picture(width: u32, height: u32, shade: u8) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        Rgb([(x as u8).wrapping_add(shade), y as u8, shade])
    })
}

fn jpeg_bytes(img: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new(&mut out)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

/// A JPEG whose EXIF says it must be turned a quarter turn (orientation 6).
fn with_orientation_six(jpeg: &[u8]) -> Vec<u8> {
    let tiff = [
        b"II*\0".as_slice(),
        &8u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &0x0112u16.to_le_bytes(),
        &3u16.to_le_bytes(),
        &1u32.to_le_bytes(),
        &6u16.to_le_bytes(),
        &[0, 0],
        &0u32.to_le_bytes(),
    ]
    .concat();
    let payload = [b"Exif\0\0".as_slice(), &tiff].concat();
    let mut segment = vec![0xFF, 0xE1];
    segment.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    segment.extend_from_slice(&payload);
    [&jpeg[..2], &segment, &jpeg[2..]].concat()
}

/// Lines of `count` lines, "line 1" to "line count", each ending in a newline.
fn numbered_lines(count: u32) -> String {
    (1..=count).map(|n| format!("line {n}\n")).collect()
}

/// Starts an engine with one chosen folder holding `files` (name, contents), and waits
/// until all of them are indexed and every photo has its vector.
fn indexed(files: &[(&str, Vec<u8>)], photos: u64) -> (Home, Engine, Client, PathBuf) {
    let home = Home::new();
    let docs = home.docs();
    for (name, bytes) in files {
        fs::write(docs.join(name), bytes).unwrap();
    }
    let engine = start(&home);
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(files.len() as u64);
    wait_until("the photos to be indexed", WAIT, || {
        client.status().photos.indexed == photos
    });
    (home, engine, client, docs)
}

/// The indexed item with this name, found by a search for the token.
fn find(client: &mut Client, name: &str) -> ResultItem {
    let mut found = None;
    wait_until("the file to be searchable", WAIT, || {
        let reply = client
            .request(Body::Search {
                query: TOKEN.to_string(),
                limit: 200,
                photos: true,
                apps: false,
            })
            .pop()
            .unwrap()
            .body;
        if let ReplyBody::Results { items, photos, .. } = reply {
            found = items
                .into_iter()
                .chain(photos)
                .find(|item| item.name == name);
        }
        found.is_some()
    });
    found.unwrap()
}

fn preview_body(
    client: &mut Client,
    file_id: i64,
    path: &str,
    line: Option<u32>,
    max_px: Option<u32>,
) -> ReplyBody {
    client
        .request(Body::Preview {
            file_id,
            path: path.to_string(),
            line,
            page: None,
            max_px,
        })
        .pop()
        .unwrap()
        .body
}

fn preview(client: &mut Client, item: &ResultItem) -> Preview {
    expect_preview(preview_body(client, item.id, &item.path, None, None))
}

fn expect_preview(body: ReplyBody) -> Preview {
    match body {
        ReplyBody::Preview { preview } => preview,
        other => panic!("wanted a preview, got {other:?}"),
    }
}

fn expect_error(body: ReplyBody, code: &str) {
    match body {
        ReplyBody::Error { code: got, .. } => assert_eq!(got, code),
        other => panic!("wanted {code}, got {other:?}"),
    }
}

fn reason(content: &PreviewContent) -> &str {
    match content {
        PreviewContent::None { reason } => reason,
        other => panic!("wanted no content, got {other:?}"),
    }
}

/// The text of a preview, with its first line and whether it was cut.
fn text_of(content: &PreviewContent) -> (&str, u32, bool) {
    match content {
        PreviewContent::Text {
            text,
            first_line,
            truncated,
        } => (text, *first_line, *truncated),
        other => panic!("wanted text, got {other:?}"),
    }
}

/// The JPEG of a preview, decoded, with its stated size.
fn image_of(content: &PreviewContent) -> (spotcast_models::image::DynamicImage, u32, u32) {
    match content {
        PreviewContent::Image {
            jpeg,
            width,
            height,
        } => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(jpeg)
                .unwrap();
            (load_from_memory(&bytes).unwrap(), *width, *height)
        }
        other => panic!("wanted an image, got {other:?}"),
    }
}

#[test]
fn text_comes_from_the_index_with_its_details() {
    let (_home, engine, mut client, docs) =
        indexed(&[("zebra one.txt", b"zebra one\ntwo\n".to_vec())], 0);
    let item = find(&mut client, "zebra one.txt");
    let p = preview(&mut client, &item);
    assert_eq!(p.file_id, item.id);
    assert_eq!(p.path, item.path);
    assert_eq!(p.name, "zebra one.txt");
    assert_eq!(p.kind, "text");
    assert_eq!(p.size, 14);
    assert!(p.exists);
    let modified = fs::metadata(docs.join("zebra one.txt"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(p.modified, modified as i64);
    assert_eq!(text_of(&p.content), ("zebra one\ntwo\n", 1, false),);
    engine.stop();
}

#[test]
fn a_line_window_starts_five_lines_before_the_line_and_agrees_with_search() {
    let mut text = numbered_lines(30);
    text = text.replace("line 17\n", "zebra needle\n");
    let (_home, engine, mut client, _docs) = indexed(&[("zebra.txt", text.into_bytes())], 0);
    let found = wait_for_contents(&mut client, "needle");
    assert_eq!(found.line, Some(17));
    let id = found.id;
    let path = found.path.clone();

    let at = |client: &mut Client, line| {
        expect_preview(preview_body(client, id, &path, Some(line), None))
    };
    let p17 = at(&mut client, 17);
    let (text, first, truncated) = text_of(&p17.content);
    assert_eq!(first, 12, "five lines before line 17");
    assert!(text.starts_with("line 12\n"));
    assert!(
        text.contains("zebra needle\n"),
        "the line asked for is shown"
    );
    assert!(!truncated);

    // The first and the last line, and a line near each end.
    let p1 = at(&mut client, 1);
    let (text, first, _) = text_of(&p1.content);
    assert_eq!((first, text.starts_with("line 1\n")), (1, true));
    let p2 = at(&mut client, 2);
    let (text, first, _) = text_of(&p2.content);
    assert_eq!(first, 1);
    assert!(text.starts_with("line 1\nline 2\n"));
    let p30 = at(&mut client, 30);
    let (text, first, _) = text_of(&p30.content);
    assert_eq!(first, 25);
    assert!(text.ends_with("line 30\n"));
    engine.stop();
}

/// Searches for `needle` until a file with that text is found.
fn wait_for_contents(client: &mut Client, needle: &str) -> ResultItem {
    let mut found = None;
    wait_until("the text to be searchable", WAIT, || {
        found = client
            .search(needle)
            .into_iter()
            .find(|item| item.reason == spotcast_proto::Reason::Contents);
        found.is_some()
    });
    found.unwrap()
}

#[test]
fn a_long_text_is_cut_to_sixteen_kib_on_a_character_boundary() {
    // Five lines of about 10 KB each, of three-byte characters, so the stored text spans
    // more than one section.
    let body: String = (1..=5)
        .map(|n| format!("{n} {}\n", "文".repeat(3333)))
        .collect();
    let (_home, engine, mut client, _docs) = indexed(&[("zebra long.txt", body.into_bytes())], 0);
    let item = find(&mut client, "zebra long.txt");
    let id = item.id;

    let whole = expect_preview(preview_body(&mut client, id, &item.path, None, None));
    let (text, first, truncated) = text_of(&whole.content);
    assert_eq!(first, 1);
    assert!(truncated);
    assert!(
        text.len() <= 16 * 1024 && text.len() > 16 * 1024 - 4,
        "{}",
        text.len()
    );
    assert!(text.starts_with("1 文"));

    let at_five = expect_preview(preview_body(&mut client, id, &item.path, Some(5), None));
    let (text, first, truncated) = text_of(&at_five.content);
    // Each line is about 10 KB, so line 4 is the first that fits with line 5.
    assert_eq!(first, 4);
    assert!(text.contains("5 文"), "the line asked for is shown");
    assert!(text.len() <= 16 * 1024);
    assert!(truncated);
    engine.stop();
}

#[test]
fn files_whose_contents_may_not_be_read_give_no_text() {
    let (_home, engine, mut client, _docs) = indexed(
        &[
            ("id_rsa_zebra.txt", b"zebra SECRET-TEXT\n".to_vec()),
            ("zebra.pem", b"zebra SECRET-KEY\n".to_vec()),
            ("zebra.bin", b"zebra binary\n".to_vec()),
        ],
        0,
    );
    let key = find(&mut client, "id_rsa_zebra.txt");
    let p = preview(&mut client, &key);
    assert_eq!(reason(&p.content), REASON_NEVER);
    let wire = serde_json::to_string(&p).unwrap();
    assert!(
        !wire.contains("SECRET"),
        "the contents never leave the engine"
    );

    // A key extension is never read, and another kind of file has no preview.
    let pem = find(&mut client, "zebra.pem");
    let p = preview(&mut client, &pem);
    assert_eq!(reason(&p.content), REASON_NEVER);
    assert!(!serde_json::to_string(&p).unwrap().contains("SECRET"));
    let bin = find(&mut client, "zebra.bin");
    assert_eq!(
        reason(&preview(&mut client, &bin).content),
        REASON_NO_PREVIEW
    );
    engine.stop();
}

#[test]
fn wrong_id_and_path_pairs_and_dotted_paths_are_not_found() {
    let (home, engine, mut client, docs) = indexed(
        &[
            ("zebra one.txt", b"one\n".to_vec()),
            ("zebra two.txt", b"two\n".to_vec()),
        ],
        0,
    );
    let one = find(&mut client, "zebra one.txt");
    let two = find(&mut client, "zebra two.txt");
    expect_error(
        preview_body(&mut client, one.id, &two.path, None, None),
        error_code::NOT_FOUND,
    );
    expect_error(
        preview_body(&mut client, two.id, &one.path, None, None),
        error_code::NOT_FOUND,
    );
    let dotted = format!("{}/../docs/zebra one.txt", docs.display());
    expect_error(
        preview_body(&mut client, one.id, &dotted, None, None),
        error_code::NOT_FOUND,
    );
    // A file in the same home folder, but not in a chosen folder.
    let outside = home.dir.path().join("zebra outside.txt");
    fs::write(&outside, "outside\n").unwrap();
    expect_error(
        preview_body(&mut client, one.id, outside.to_str().unwrap(), None, None),
        error_code::NOT_FOUND,
    );
    // The thumbnail check is the same, and a text file has none.
    expect_error(
        client
            .request(Body::Thumbnail {
                file_id: one.id,
                path: two.path.clone(),
            })
            .pop()
            .unwrap()
            .body,
        error_code::NOT_FOUND,
    );
    engine.stop();
}

#[test]
fn a_deleted_text_file_keeps_its_stored_text() {
    let (_home, engine, mut client, docs) =
        indexed(&[("zebra kept.txt", b"zebra kept text\n".to_vec())], 0);
    let item = find(&mut client, "zebra kept.txt");
    fs::remove_file(docs.join("zebra kept.txt")).unwrap();
    // The watcher waits 300 ms of quiet before it removes the entry, so this request
    // is answered while the entry is still there (as in the `resolve` tests).
    let p = preview(&mut client, &item);
    assert!(!p.exists);
    assert_eq!(text_of(&p.content), ("zebra kept text\n", 1, false));
    engine.stop();
}

#[test]
fn a_deleted_photo_shows_its_thumbnail_and_a_deleted_icon_says_so() {
    let (_home, engine, mut client, docs) = indexed(
        &[
            ("zebra photo.jpg", jpeg_bytes(&picture(200, 150, 10))),
            ("zebra icon.png", {
                let mut out = Vec::new();
                DynamicImage::ImageRgb8(picture(64, 64, 20))
                    .write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png)
                    .unwrap();
                out
            }),
        ],
        1,
    );
    let photo = find(&mut client, "zebra photo.jpg");
    let icon = find(&mut client, "zebra icon.png");
    fs::remove_file(docs.join("zebra photo.jpg")).unwrap();
    fs::remove_file(docs.join("zebra icon.png")).unwrap();
    let photo_p = preview(&mut client, &photo);
    assert!(!photo_p.exists);
    let (_img, width, height) = image_of(&photo_p.content);
    assert_eq!((width, height), (200, 150), "the stored size is shown");
    let icon_p = preview(&mut client, &icon);
    assert!(!icon_p.exists);
    assert_eq!(reason(&icon_p.content), REASON_GONE);
    engine.stop();
}

#[test]
fn a_file_replaced_by_a_link_is_not_followed() {
    let (home, engine, mut client, docs) = indexed(
        &[
            ("zebra photo.jpg", jpeg_bytes(&picture(200, 150, 10))),
            ("zebra note.txt", b"stored note\n".to_vec()),
        ],
        1,
    );
    // The link points at a larger picture outside the chosen folder.
    let elsewhere = home.dir.path().join("elsewhere.jpg");
    fs::write(&elsewhere, jpeg_bytes(&picture(400, 300, 99))).unwrap();
    let photo = find(&mut client, "zebra photo.jpg");
    let note = find(&mut client, "zebra note.txt");
    fs::remove_file(docs.join("zebra photo.jpg")).unwrap();
    symlink(&elsewhere, docs.join("zebra photo.jpg")).unwrap();
    fs::remove_file(docs.join("zebra note.txt")).unwrap();
    symlink(&elsewhere, docs.join("zebra note.txt")).unwrap();

    let p = preview(&mut client, &photo);
    assert!(p.exists, "a link is still on disk");
    let (img, width, height) = image_of(&p.content);
    assert_eq!(
        (width, height),
        (200, 150),
        "the stored picture, not the link's"
    );
    assert_eq!((img.width(), img.height()), (200, 150));
    let n = preview(&mut client, &note);
    assert_eq!(text_of(&n.content), ("stored note\n", 1, false));
    engine.stop();
}

#[test]
fn a_broken_photo_has_no_picture() {
    let (_home, engine, mut client, _docs) = indexed(
        &[("zebra broken.png", b"this is not a picture".to_vec())],
        0,
    );
    let item = find(&mut client, "zebra broken.png");
    let p = preview(&mut client, &item);
    assert_eq!(reason(&p.content), REASON_CANNOT_SHOW);
    engine.stop();
}

#[test]
fn an_exif_rotated_photo_has_its_sides_swapped() {
    // Stored as 200 wide and 100 tall, turned a quarter, so the picture is 100 wide and
    // 200 tall.
    let turned = with_orientation_six(&jpeg_bytes(&picture(200, 100, 40)));
    let (_home, engine, mut client, _docs) = indexed(&[("zebra turned.jpg", turned)], 1);
    let item = find(&mut client, "zebra turned.jpg");
    let p = preview(&mut client, &item);
    let (img, width, height) = image_of(&p.content);
    assert_eq!((width, height), (100, 200));
    assert_eq!((img.width(), img.height()), (100, 200));

    let small = expect_preview(preview_body(
        &mut client,
        item.id,
        &item.path,
        None,
        Some(64),
    ));
    let (img, width, height) = image_of(&small.content);
    assert_eq!(
        (width, height),
        (100, 200),
        "the original size is always given"
    );
    assert_eq!((img.width(), img.height()), (32, 64));
    engine.stop();
}

#[test]
fn max_px_is_checked_and_a_photo_is_never_enlarged() {
    let (_home, engine, mut client, _docs) = indexed(
        &[
            ("zebra big.jpg", jpeg_bytes(&picture(2000, 1000, 5))),
            ("zebra small.jpg", jpeg_bytes(&picture(200, 150, 7))),
        ],
        2,
    );
    let big = find(&mut client, "zebra big.jpg");
    let small = find(&mut client, "zebra small.jpg");

    let default = preview(&mut client, &big);
    let (img, width, height) = image_of(&default.content);
    assert_eq!((width, height), (2000, 1000));
    assert_eq!(
        (img.width(), img.height()),
        (800, 400),
        "the default is 800"
    );

    let at = |client: &mut Client, id, path: &str, px| {
        expect_preview(preview_body(client, id, path, None, Some(px)))
    };
    let (img, _, _) = image_of(&at(&mut client, big.id, &big.path, 1600).content);
    assert_eq!((img.width(), img.height()), (1600, 800));
    let (img, _, _) = image_of(&at(&mut client, big.id, &big.path, 64).content);
    assert_eq!((img.width(), img.height()), (64, 32));
    let (img, _, _) = image_of(&at(&mut client, small.id, &small.path, 1600).content);
    assert_eq!((img.width(), img.height()), (200, 150), "never enlarged");

    for bad in [0, 63, 1601, u32::MAX] {
        expect_error(
            preview_body(&mut client, big.id, &big.path, None, Some(bad)),
            error_code::INVALID,
        );
    }
    engine.stop();
}

#[test]
fn thumbnails_are_stored_jpegs_and_odd_names_work() {
    let names = [
        "zebra a b.txt",
        "zebra it's \"quoted\".txt",
        "zebra ünï 文件.txt",
        "zebra 100%.txt",
        "zebra #1 ?.txt",
    ];
    let mut files: Vec<(&str, Vec<u8>)> = names
        .iter()
        .map(|n| (*n, format!("text of {n}\n").into_bytes()))
        .collect();
    files.push(("zebra ünï.jpg", jpeg_bytes(&picture(200, 150, 3))));
    let (_home, engine, mut client, _docs) = indexed(&files, 1);

    for name in names {
        let item = find(&mut client, name);
        let p = preview(&mut client, &item);
        assert_eq!(text_of(&p.content).0, format!("text of {name}\n"), "{name}");
    }

    let photo = find(&mut client, "zebra ünï.jpg");
    let body = client
        .request(Body::Thumbnail {
            file_id: photo.id,
            path: photo.path.clone(),
        })
        .pop()
        .unwrap()
        .body;
    let jpeg = match body {
        ReplyBody::Thumbnail { jpeg } => jpeg,
        other => panic!("wanted a thumbnail, got {other:?}"),
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(jpeg)
        .unwrap();
    let img = load_from_memory(&bytes).unwrap();
    assert_eq!((img.width(), img.height()), (200, 150));
    engine.stop();
}
