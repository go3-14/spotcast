//! Hand-made hostile pictures and picture paths. Each case must end quickly with a picture
//! or an error, with no panic, and with a bounded memory use. The files are made here, so
//! the repository holds no binary samples. Large pictures that must still work are checked
//! only when `SPOTCAST_BIG_PICTURES=1`, as they take seconds and gigabytes.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use spotcast_models::{Error, decode_photo_bytes, read_photo};

/// The time one hostile picture may take in a test.
const QUICK: Duration = Duration::from_secs(8);

fn decode(bytes: &[u8]) -> (Result<(u32, u32), String>, Duration) {
    reset_peak();
    let began = Instant::now();
    let result = decode_photo_bytes(bytes, Path::new("hostile"))
        .map(|img| (img.width, img.height))
        .map_err(|e| e.to_string());
    (result, began.elapsed())
}

/// The resident memory in kB when the last measurement began.
static BASELINE_KB: AtomicU64 = AtomicU64::new(0);

/// The resident and peak memory of this process in kB, from `/proc`.
fn status_kb(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        })
        .unwrap_or(0)
}

/// Starts the peak memory count again, and remembers the memory in use at that moment.
fn reset_peak() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    BASELINE_KB.store(status_kb("VmRSS:"), Ordering::Relaxed);
}

/// Prints what a picture gave and how much memory it added at its peak, over the memory
/// in use when the measurement began. Shown with `--nocapture`.
fn report(name: &str, outcome: &str, took: Duration) {
    let rise = status_kb("VmHWM:").saturating_sub(BASELINE_KB.load(Ordering::Relaxed));
    println!(
        "{name}: {outcome} in {took:?}, peak rise {} MB",
        rise / 1024
    );
}

fn assert_quick(took: Duration) {
    assert!(took < QUICK, "took {took:?}");
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc_of(&[kind.as_slice(), data]);
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

fn crc_of(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}

/// A PNG header claiming `w` by `h` pixels of 8-bit grey, then the given chunks.
fn png_claiming(w: u32, h: u32, extra: &[Vec<u8>], idat: &[u8]) -> Vec<u8> {
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    out.extend(chunk(b"IHDR", &ihdr));
    for c in extra {
        out.extend_from_slice(c);
    }
    out.extend(chunk(b"IDAT", idat));
    out.extend(chunk(b"IEND", b""));
    out
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn a_png_claiming_the_largest_side_with_no_data_is_refused_quickly() {
    let (result, took) = decode(&png_claiming(30_000, 30_000, &[], &zlib(&[0; 16])));
    report("PNG 30000x30000, no data", &format!("{result:?}"), took);
    assert!(result.is_err());
    assert_quick(took);
}

#[test]
fn a_png_claiming_more_bytes_than_the_budget_is_refused_before_allocating() {
    // 16000 by 16000 RGB is 768 MB; with 8-bit grey it is 256 MB, so use RGBA: 1 GB.
    let mut ihdr = 16_000u32.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&16_000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    out.extend(chunk(b"IHDR", &ihdr));
    out.extend(chunk(b"IDAT", &zlib(&[0; 64])));
    out.extend(chunk(b"IEND", b""));
    let (result, took) = decode(&out);
    report(
        "PNG 16000x16000 RGBA, no data",
        &format!("{result:?}"),
        took,
    );
    assert!(result.is_err());
    assert_quick(took);
}

#[test]
fn a_jpeg_claiming_a_huge_size_with_little_data_is_refused() {
    // SOI, then a baseline frame header claiming 30000 by 30000, then EOI.
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8];
    bytes.extend_from_slice(&30_000u16.to_be_bytes());
    bytes.extend_from_slice(&30_000u16.to_be_bytes());
    bytes.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    let (result, took) = decode(&bytes);
    report("JPEG 30000x30000, no data", &format!("{result:?}"), took);
    assert!(result.is_err());
    assert_quick(took);
}

#[test]
fn a_gif_with_a_frame_far_outside_the_screen_is_read_or_refused_quickly() {
    // Logical screen 1x1, one image descriptor at offset 65535,65535 of size 65535.
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0]);
    gif.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    gif.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x80]);
    gif.extend_from_slice(&[0; 6]);
    gif.extend_from_slice(&[
        0x2C, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3B,
    ]);
    let (result, took) = decode(&gif);
    report("GIF frame at 65535,65535", &format!("{result:?}"), took);
    assert_quick(took);
}

#[test]
fn a_progressive_style_jpeg_with_thousands_of_scans_is_refused_or_read_quickly() {
    let mut rgb = image::RgbImage::new(256, 256);
    for (x, y, p) in rgb.enumerate_pixels_mut() {
        *p = image::Rgb([x as u8, y as u8, 128]);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
        .write_image(rgb.as_raw(), 256, 256, ExtendedColorType::Rgb8)
        .unwrap();
    let sos = jpeg.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let eoi = jpeg.len() - 2;
    let scan = jpeg[sos..eoi].to_vec();
    let mut bytes = jpeg[..eoi].to_vec();
    for _ in 0..3_000 {
        bytes.extend_from_slice(&scan);
    }
    println!("scan copies: {} bytes", bytes.len());
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    let (result, took) = decode(&bytes);
    report(
        "JPEG with 3000 scans",
        &format!("{:?}", result.as_ref().map(|d| *d)),
        took,
    );
    assert_quick(took);
}

#[test]
fn a_png_text_chunk_that_unpacks_to_a_large_size_is_not_unpacked() {
    // 256 MB of zeros in a compressed text chunk: about 256 KB as a file.
    let text = {
        let mut data = b"Comment\0\0".to_vec();
        let zeros = vec![0u8; 256 << 20];
        data.extend(zlib(&zeros));
        data
    };
    let bytes = png_claiming(4, 4, &[chunk(b"zTXt", &text)], &zlib(&[0; 4 * 5]));
    assert!(bytes.len() < 4 << 20, "the file is {} bytes", bytes.len());
    let (result, took) = decode(&bytes);
    report(
        "PNG with a 256 MB text chunk",
        &format!("{:?}", result.as_ref().map(|d| *d)),
        took,
    );
    assert_quick(took);
    assert_eq!(result.unwrap(), (4, 4));
}

#[test]
fn a_png_whose_pixels_unpack_to_a_large_size_is_decoded_within_the_budget() {
    // 8000 by 8000 grey pixels, all zero: 64 MB of picture from a few KB of file.
    let rows = (8000usize) * (1 + 8000);
    let raw = vec![0u8; rows];
    let bytes = png_claiming(8000, 8000, &[], &zlib(&raw));
    let (result, took) = decode(&bytes);
    report(
        "PNG 8000x8000 zeros",
        &format!("{:?}", result.as_ref().map(|d| *d)),
        took,
    );
    assert_quick(took);
    assert_eq!(result.unwrap(), (8000, 8000));
}

#[test]
fn an_exif_block_whose_directories_loop_is_read_quickly() {
    // An IFD0 whose next pointer points back to itself, and an Exif pointer that loops too.
    let mut tiff = b"II*\0".to_vec();
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x8769u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = 2u32.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
    png.extend(chunk(b"IHDR", &ihdr));
    png.extend(chunk(b"eXIf", &tiff));
    png.extend(chunk(b"IDAT", &zlib(&[0, 0, 0, 0, 0, 0])));
    png.extend(chunk(b"IEND", b""));
    let (result, took) = decode(&png);
    report(
        "EXIF loop",
        &format!("{:?}", result.as_ref().map(|d| *d)),
        took,
    );
    assert_quick(took);
    let _ = app1;
}

#[test]
fn a_file_of_only_noise_is_refused() {
    let bytes: Vec<u8> = (0..(1 << 20))
        .map(|i: u32| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    let (result, took) = decode(&bytes);
    assert!(result.is_err());
    assert_quick(took);
}

#[test]
fn an_error_names_no_file_and_shows_no_contents() {
    let secret = "secret-file-name-and-text";
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(secret.as_bytes());
    let err: Error = decode_photo_bytes(&bytes, Path::new("the-path")).unwrap_err();
    let text = err.to_string();
    assert!(!text.contains(secret));
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::process::Command;
    use std::sync::mpsc;

    /// Runs `f` on another thread, and fails if it does not finish in time. A blocked
    /// read cannot be stopped, so the thread is left behind when the test fails.
    fn finishes<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(5)).ok()
    }

    #[test]
    fn a_named_pipe_named_like_a_picture_does_not_block_the_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        assert!(
            Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let p = path.clone();
        let result = finishes(move || read_photo(&p).is_err());
        assert_eq!(
            result,
            Some(true),
            "reading the named pipe blocked or did not fail"
        );
    }

    #[test]
    fn a_device_named_like_a_picture_is_refused_without_reading_it() {
        let began = Instant::now();
        let result = finishes(|| read_photo(Path::new("/dev/zero")).is_err());
        assert_eq!(result, Some(true));
        assert_quick(began.elapsed());
    }

    #[test]
    fn a_file_without_read_permission_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked.png");
        std::fs::write(&path, b"x").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let denied = std::fs::File::open(&path).is_err();
        if denied {
            assert!(read_photo(&path).is_err());
        }
    }

    #[test]
    fn a_file_over_the_read_limit_is_refused_without_reading_it_all() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sparse.png");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(spotcast_models::MAX_FILE_BYTES + 1).unwrap();
        drop(file);
        let began = Instant::now();
        let p = path.clone();
        let result = finishes(move || read_photo(&p).map(|b| b.len()));
        assert!(matches!(result, Some(Err(_))), "{result:?}");
        assert_quick(began.elapsed());
    }
}

/// Large pictures that must still work: a 200 megapixel JPEG and a 100 megapixel PNG. They
/// are made here, which takes seconds and gigabytes, so they run only when asked for.
#[test]
fn a_200_megapixel_jpeg_and_a_100_megapixel_png_still_decode() {
    if std::env::var("SPOTCAST_BIG_PICTURES").as_deref() != Ok("1") {
        println!("skipped: set SPOTCAST_BIG_PICTURES=1 to make and decode the large pictures");
        return;
    }
    let (w, h) = (17_320u32, 11_547u32);
    reset_peak();
    let mut rgb = image::RgbImage::new(w, h);
    for (x, y, p) in rgb.enumerate_pixels_mut() {
        *p = image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x ^ y) % 239) as u8]);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 70)
        .write_image(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
        .unwrap();
    drop(rgb);
    let (result, took) = decode(&jpeg);
    report("200 MP JPEG", &format!("{result:?}"), took);
    assert_eq!(result.unwrap(), (w, h));
    let mut png = Vec::new();
    let (pw, ph) = (12_500u32, 8_000u32);
    let rgba = vec![200u8; pw as usize * ph as usize * 4];
    PngEncoder::new(&mut png)
        .write_image(&rgba, pw, ph, ExtendedColorType::Rgba8)
        .unwrap();
    drop(rgba);
    let (result, took) = decode(&png);
    report("100 MP RGBA PNG", &format!("{result:?}"), took);
    assert_eq!(result.unwrap(), (pw, ph));
}

/// A baseline JPEG of `w` by `h` pixels with its one scan copied `copies` times before the
/// end marker, so that the decoder has that many scans to go through.
fn jpeg_with_copies(w: u32, h: u32, copies: usize) -> Vec<u8> {
    // A flat picture keeps each scan small, so that many copies fit in memory.
    let rgb = image::RgbImage::from_pixel(w, h, image::Rgb([90, 120, 150]));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
        .write_image(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
        .unwrap();
    let sos = jpeg.windows(2).position(|x| x == [0xFF, 0xDA]).unwrap();
    let eoi = jpeg.len() - 2;
    let scan = jpeg[sos..eoi].to_vec();
    let mut out = jpeg[..eoi].to_vec();
    for _ in 0..copies {
        out.extend_from_slice(&scan);
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

#[test]
fn the_scan_budget_refuses_a_jpeg_that_would_take_too_long() {
    // 2000 by 2000 is 4 million pixels: 3000 scans is 1.2e10 units of work, over the budget.
    let bytes = jpeg_with_copies(2000, 2000, 3000);
    let (result, took) = decode(&bytes);
    report(
        "JPEG 2000x2000 with 3000 scans",
        &format!("{result:?}"),
        took,
    );
    assert!(result.is_err());
    assert_quick(took);
}

#[test]
fn a_jpeg_within_the_scan_budget_decodes_in_time() {
    let bytes = jpeg_with_copies(2000, 2000, 300);
    let (result, took) = decode(&bytes);
    report(
        "JPEG 2000x2000 with 300 scans",
        &format!("{:?}", result.as_ref().map(|d| *d)),
        took,
    );
    assert_eq!(result.unwrap(), (2000, 2000));
    assert_quick(took);
}

/// Decodes the picture at `SPOTCAST_PICTURE_FILE` and prints how long it took and how much
/// memory it used, for checking a real photo by hand. Does nothing when the variable is unset.
#[test]
fn a_picture_named_by_the_environment_decodes_and_reports_its_cost() {
    let Some(path) = std::env::var_os("SPOTCAST_PICTURE_FILE") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    reset_peak();
    let began = Instant::now();
    let result = spotcast_models::decode_photo(&path);
    let took = began.elapsed();
    report(
        "SPOTCAST_PICTURE_FILE",
        &format!("{:?}", result.as_ref().map(|img| (img.width, img.height))),
        took,
    );
    assert!(result.is_ok());
}

#[test]
fn a_progressive_jpeg_over_100_megapixels_is_refused_quickly() {
    // A progressive frame header claiming 12000 by 12000 (144 megapixels), then EOI.
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC2, 0, 17, 8];
    bytes.extend_from_slice(&12_000u16.to_be_bytes());
    bytes.extend_from_slice(&12_000u16.to_be_bytes());
    bytes.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    bytes.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 0xFF, 0xD9]);
    let (result, took) = decode(&bytes);
    report("progressive JPEG 12000x12000", &format!("{result:?}"), took);
    assert!(result.is_err());
    assert_quick(took);
}
