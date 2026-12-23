//! decode_photo: formats, EXIF, transparency, and files that must be refused.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use spotcast_models::{Error, decode_photo};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("spotcast-decode-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn encode(img: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn gradient(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        Rgb([
            (x * 7 % 256) as u8,
            (y * 5 % 256) as u8,
            ((x + y) % 256) as u8,
        ])
    })
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn every_supported_format_decodes() {
    let dir = temp_dir("formats");
    let img = DynamicImage::ImageRgb8(gradient(40, 30));
    for (name, format) in [
        ("a.jpg", ImageFormat::Jpeg),
        ("a.png", ImageFormat::Png),
        ("a.webp", ImageFormat::WebP),
        ("a.gif", ImageFormat::Gif),
        ("a.bmp", ImageFormat::Bmp),
    ] {
        let path = dir.join(name);
        fs::write(&path, encode(&img, format)).unwrap();
        let out = decode_photo(&path)
            .unwrap_or_else(|e| panic!("{name}: {e}"))
            .image;
        assert_eq!(out.dimensions(), (40, 30), "{name}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_format_comes_from_the_content_not_the_extension() {
    let dir = temp_dir("sniff");
    let img = DynamicImage::ImageRgb8(gradient(20, 20));
    fs::write(dir.join("png_called.jpg"), encode(&img, ImageFormat::Png)).unwrap();
    fs::write(dir.join("jpeg_called.png"), encode(&img, ImageFormat::Jpeg)).unwrap();
    fs::write(dir.join("no_extension"), encode(&img, ImageFormat::Bmp)).unwrap();
    for name in ["png_called.jpg", "jpeg_called.png", "no_extension"] {
        assert!(decode_photo(&dir.join(name)).is_ok(), "{name}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_gif_gives_its_first_frame() {
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame};

    let dir = temp_dir("gif");
    let path = dir.join("two.gif");
    let red = RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 255]));
    let blue = RgbaImage::from_pixel(8, 8, Rgba([0, 0, 255, 255]));
    {
        let mut encoder = GifEncoder::new(fs::File::create(&path).unwrap());
        for frame in [red, blue] {
            encoder
                .encode_frame(Frame::from_parts(
                    frame,
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ))
                .unwrap();
        }
    }
    let out = decode_photo(&path).unwrap().image;
    let px = out.get_pixel(4, 4).0;
    assert!(
        px[0] > 200 && px[2] < 60,
        "expected the red first frame, got {px:?}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn exif_orientation_is_applied() {
    // Stored 400x240 with orientation 6, so a viewer shows it as 240x400.
    let out = decode_photo(&fixture("exif_rotated.jpg")).unwrap().image;
    assert_eq!(out.dimensions(), (240, 400));
    // The yellow marker drawn at the stored top-left ends up at the top-right after a
    // 90 degree clockwise turn. Look for a yellow pixel there and not at the top-left.
    let yellow = |x, y| {
        let p = out.get_pixel(x, y).0;
        p[0] > 200 && p[1] > 170 && p[2] < 90
    };
    assert!(yellow(236, 3), "marker should be at the top-right");
    assert!(!yellow(3, 3), "marker must not stay at the top-left");
}

#[test]
fn transparency_is_composited_onto_white() {
    let dir = temp_dir("alpha");
    let mut img = RgbaImage::new(4, 1);
    img.put_pixel(0, 0, Rgba([255, 0, 0, 0])); // fully clear: white, whatever the colour
    img.put_pixel(1, 0, Rgba([0, 0, 0, 255])); // opaque: unchanged
    img.put_pixel(2, 0, Rgba([0, 0, 0, 128])); // half: mid grey
    img.put_pixel(3, 0, Rgba([10, 20, 30, 255]));
    let path = dir.join("t.png");
    img.save(&path).unwrap();
    let out = decode_photo(&path).unwrap().image;
    assert_eq!(out.get_pixel(0, 0).0, [255, 255, 255]);
    assert_eq!(out.get_pixel(1, 0).0, [0, 0, 0]);
    let mid = out.get_pixel(2, 0).0;
    assert!(mid.iter().all(|&v| (126..=128).contains(&v)), "{mid:?}");
    assert_eq!(out.get_pixel(3, 0).0, [10, 20, 30]);

    // Grey with alpha takes the same route.
    let la = DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_pixel(
        2,
        2,
        image::LumaA([0, 0]),
    ));
    let path = dir.join("la.png");
    la.save(&path).unwrap();
    assert_eq!(
        decode_photo(&path).unwrap().image.get_pixel(0, 0).0,
        [255, 255, 255]
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn greyscale_becomes_rgb() {
    let out = decode_photo(&fixture("grey.png")).unwrap().image;
    let p = out.get_pixel(10, 10).0;
    assert!(p[0] == p[1] && p[1] == p[2]);
}

#[test]
fn bad_files_are_errors_not_panics() {
    let dir = temp_dir("bad");
    let good_png = encode(&DynamicImage::ImageRgb8(gradient(64, 64)), ImageFormat::Png);
    let good_jpeg = encode(
        &DynamicImage::ImageRgb8(gradient(64, 64)),
        ImageFormat::Jpeg,
    );
    let good_webp = encode(
        &DynamicImage::ImageRgb8(gradient(64, 64)),
        ImageFormat::WebP,
    );

    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("one byte", vec![0xff]),
        ("text", b"this is not a picture, just words".to_vec()),
        ("zeros", vec![0; 4096]),
        ("png header only", good_png[..8].to_vec()),
        ("truncated png", good_png[..good_png.len() / 2].to_vec()),
        ("truncated jpeg", good_jpeg[..good_jpeg.len() / 2].to_vec()),
        ("jpeg magic only", good_jpeg[..4].to_vec()),
        ("truncated webp", good_webp[..good_webp.len() / 2].to_vec()),
    ];
    // Corrupt the middle of otherwise good files.
    for (label, good) in [
        ("png", &good_png),
        ("jpeg", &good_jpeg),
        ("webp", &good_webp),
    ] {
        let mut bad = good.clone();
        let mid = bad.len() / 2;
        for b in &mut bad[mid..mid + 40] {
            *b = !*b;
        }
        cases.push((Box::leak(format!("corrupt {label}").into_boxed_str()), bad));
    }

    for (label, bytes) in cases {
        let path = dir.join("case.bin");
        fs::write(&path, &bytes).unwrap();
        let result = decode_photo(&path);
        // A flipped byte inside pixel data can still decode; it just must not panic.
        if label.starts_with("corrupt") {
            continue;
        }
        let err = result
            .err()
            .unwrap_or_else(|| panic!("{label} should fail"));
        assert!(
            err.to_string().contains("case.bin"),
            "{label}: message should name the file: {err}"
        );
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_missing_file_names_itself() {
    let err = decode_photo(Path::new("/nonexistent/where/photo.jpg")).unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err}");
    assert!(err.to_string().contains("photo.jpg"));
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A PNG that claims a size but holds no pixel data: what a decompression bomb looks like
/// before it is inflated.
fn png_claiming(width: u32, height: u32, color_type: u8) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(data);
        let mut crc_input = kind.to_vec();
        crc_input.extend(data);
        out.extend(crc32(&crc_input).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend(width.to_be_bytes());
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, color_type, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    // A tiny deflate stream of zeros.
    chunk(
        b"IDAT",
        &[0x78, 0x9c, 0x63, 0x60, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01],
    );
    chunk(b"IEND", &[]);
    out
}

#[test]
fn decompression_bombs_are_refused() {
    let dir = temp_dir("bomb");
    // Too wide for the dimension limit.
    let wide = dir.join("wide.png");
    fs::write(&wide, png_claiming(100_000, 10, 2)).unwrap();
    let err = decode_photo(&wide).unwrap_err();
    assert!(matches!(err, Error::ImageTooLarge { .. }), "{err}");

    // Within the dimension limit but about 3.6 GB of pixels, more than the allocation limit.
    let big = dir.join("big.png");
    fs::write(&big, png_claiming(30_000, 30_000, 6)).unwrap();
    let err = decode_photo(&big).unwrap_err();
    assert!(matches!(err, Error::ImageTooLarge { .. }), "{err}");
    assert!(err.to_string().contains("big.png"));

    // Zero-sized.
    let zero = dir.join("zero.png");
    fs::write(&zero, png_claiming(0, 0, 2)).unwrap();
    assert!(decode_photo(&zero).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn thumbnails_keep_the_aspect_ratio_and_are_never_enlarged() {
    let big = gradient(1000, 500);
    let jpeg = spotcast_models::make_thumbnail(&big, 256).unwrap();
    let back = image::load_from_memory(&jpeg).unwrap();
    assert_eq!((back.width(), back.height()), (256, 128));

    let small = gradient(100, 50);
    let jpeg = spotcast_models::make_thumbnail(&small, 256).unwrap();
    let back = image::load_from_memory(&jpeg).unwrap();
    assert_eq!((back.width(), back.height()), (100, 50));

    let thin = gradient(1, 1000);
    let jpeg = spotcast_models::make_thumbnail(&thin, 256).unwrap();
    let back = image::load_from_memory(&jpeg).unwrap();
    assert_eq!((back.width(), back.height()), (1, 256));
}

#[test]
fn bytes_decode_like_the_file_does() {
    let dir = temp_dir("bytes");
    let path = dir.join("a.png");
    let img = DynamicImage::ImageRgb8(gradient(40, 30));
    let bytes = encode(&img, ImageFormat::Png);
    std::fs::write(&path, &bytes).unwrap();
    let from_file = spotcast_models::decode_photo(&path).unwrap();
    let read = spotcast_models::read_photo(&path).unwrap();
    assert_eq!(read, bytes);
    let from_bytes = spotcast_models::decode_photo_bytes(&read, &path).unwrap();
    assert_eq!(from_file.image, from_bytes.image);
    assert_eq!(
        (from_file.width, from_file.height),
        (from_bytes.width, from_bytes.height)
    );
}
