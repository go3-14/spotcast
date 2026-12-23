//! Fuzz cases for the picture reader (`decode_photo_bytes`, also used for previews and
//! thumbnails). Each case takes a small valid picture (PNG, JPEG with EXIF orientation,
//! GIF, BMP, WebP), changes it, and decodes it. PNG changes keep the chunk checksums right.
//! A decoder panic is caught inside the reader, so it shows up here as the "crashed" error
//! and counts as a failure. Runs in a helper process; see `spotcast-core/tests/fuzz_common`.
//! Run more with `SPOTCAST_FUZZ_CASES`, and one case again with `SPOTCAST_FUZZ_START`.

#[path = "../../spotcast-core/tests/fuzz_common/mod.rs"]
mod fuzz_common;

use std::path::Path;
use std::sync::OnceLock;

use fuzz_common::{Rng, drive, mutate_bytes, mutate_png, png_chunks};
use image::codecs::bmp::BmpEncoder;
use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, Frame, ImageEncoder, RgbaImage};
use spotcast_models::{MAX_DIMENSION, decode_photo_bytes, make_thumbnail};

/// The crash message of `decode_photo_bytes`, when the decoder panicked.
const CRASHED: &str = "the decoder crashed";

/// A small gradient, as RGBA so that every format can take it.
fn gradient(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        image::Rgba([
            (x * 255 / w.max(1)) as u8,
            (y * 255 / h.max(1)) as u8,
            90,
            if x % 7 == 0 { 128 } else { 255 },
        ])
    })
}

/// A JPEG with an EXIF block that says the picture is turned by 90 degrees.
fn jpeg_with_exif(jpeg: &[u8]) -> Vec<u8> {
    let mut tiff = b"II*\0".to_vec();
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&6u16.to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    let len = (app1.len() + 2) as u16;
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// The valid samples: (name, bytes).
fn samples() -> Vec<(&'static str, Vec<u8>)> {
    let img = gradient(48, 32);
    let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(img.as_raw(), 48, 32, ExtendedColorType::Rgba8)
        .unwrap();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 80)
        .write_image(rgb.as_raw(), 48, 32, ExtendedColorType::Rgb8)
        .unwrap();
    let mut gif = Vec::new();
    GifEncoder::new(&mut gif)
        .encode_frame(Frame::new(img.clone()))
        .unwrap();
    let mut bmp = Vec::new();
    BmpEncoder::new(&mut bmp)
        .write_image(rgb.as_raw(), 48, 32, ExtendedColorType::Rgb8)
        .unwrap();
    let mut webp = Vec::new();
    WebPEncoder::new_lossless(&mut webp)
        .write_image(img.as_raw(), 48, 32, ExtendedColorType::Rgba8)
        .unwrap();
    vec![
        ("png", png),
        ("jpeg", jpeg_with_exif(&jpeg)),
        ("gif", gif),
        ("bmp", bmp),
        ("webp", webp),
    ]
}

/// The samples, made once for each run of the helper.
fn cached_samples() -> &'static [(&'static str, Vec<u8>)] {
    static SAMPLES: OnceLock<Vec<(&'static str, Vec<u8>)>> = OnceLock::new();
    SAMPLES.get_or_init(samples)
}

fn picture_case(rng: &mut Rng) {
    let samples = cached_samples();
    let (name, mut bytes) = samples[rng.below(samples.len())].clone();
    let donor = samples[rng.below(samples.len())].1.clone();
    if name == "png" && png_chunks(&bytes).is_some() && rng.one_in(2) {
        mutate_png(rng, &mut bytes, &donor);
    } else {
        mutate_bytes(rng, &mut bytes, &donor);
    }
    match decode_photo_bytes(&bytes, Path::new("sample")) {
        Ok(decoded) => {
            let (w, h) = (decoded.width, decoded.height);
            assert!(w >= 1 && h >= 1 && w <= MAX_DIMENSION && h <= MAX_DIMENSION);
            let img = &decoded.image;
            let (pw, ph) = img.dimensions();
            assert!(pw >= 1 && ph >= 1 && pw <= w && ph <= h);
            assert_eq!(img.as_raw().len(), pw as usize * ph as usize * 3);
            if rng.one_in(4) {
                let _ = make_thumbnail(img, 256);
            }
        }
        Err(e) => assert!(!e.to_string().contains(CRASHED), "the decoder panicked"),
    }
}

#[test]
fn fuzz_pictures() {
    drive("fuzz_pictures", |rng, _| picture_case(rng));
}

/// The unchanged samples must decode, or the cases would test only the first check.
#[test]
fn the_samples_decode() {
    for (name, bytes) in cached_samples() {
        let img = decode_photo_bytes(bytes, Path::new("sample"))
            .unwrap_or_else(|e| panic!("{name} sample: {e}"));
        // The JPEG is turned by its EXIF orientation, so its sides swap.
        let expected = if *name == "jpeg" { (32, 48) } else { (48, 32) };
        assert_eq!((img.width, img.height), expected, "{name} sample");
    }
}
