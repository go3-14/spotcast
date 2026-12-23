use std::io::{Cursor, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits, RgbImage};

use crate::error::{Error, Result};
use spotcast_platform::regular::open_regular;

/// JPEG quality of thumbnails.
pub const THUMBNAIL_QUALITY: u8 = 80;

/// Largest width or height accepted, in pixels.
pub const MAX_DIMENSION: u32 = 30_000;
/// Largest file read, in bytes. A phone photo is far smaller. Together with `MAX_ALLOC`
/// this keeps one picture within 1 GiB of memory: the file bytes and the decoded picture
/// are held at the same time, and nothing else large is.
pub const MAX_FILE_BYTES: u64 = 256 << 20;
/// Largest amount of memory the decoder may allocate for the picture, in bytes. A 200
/// megapixel RGB picture is about 600 MB and fits.
pub const MAX_ALLOC: u64 = 640 << 20;
/// Most work a JPEG may ask for: the number of scans times its pixels. A progressive
/// JPEG reads the whole picture once per scan. Measured here, a real 200 megapixel JPEG
/// with 10 scans took about 1.6 s, so this allows about 8 s of work. A typical phone
/// photo (10 scans) is far inside it.
pub const MAX_JPEG_SCAN_WORK: u64 = 8_000_000_000;
/// Largest progressive JPEG, in pixels. A progressive decoder keeps every coefficient of
/// the picture, about six bytes a pixel: measured, a 200 megapixel progressive JPEG peaked
/// at 1.2 GB, while the same picture as a baseline JPEG peaked at 0.65 GB.
pub const MAX_PROGRESSIVE_PIXELS: u64 = 100_000_000;

/// Reads a photo into 8-bit RGB.
///
/// The format comes from the file's content, not its extension. JPEG, PNG, WebP,
/// GIF (first frame) and BMP are supported. EXIF orientation is applied and
/// transparency is composited onto white. Oversized, corrupt, truncated and empty
/// files return an error.
pub fn decode_photo(path: &Path) -> Result<RgbImage> {
    let bytes = read_photo(path)?;
    decode_photo_bytes(&bytes, path)
}

/// Reads a photo's bytes, refusing files over `MAX_FILE_BYTES`.
pub fn read_photo(path: &Path) -> Result<Vec<u8>> {
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    // A named pipe or a device under a picture's name must not block or fill memory.
    let file = open_regular(path).map_err(|source| {
        if source.kind() == std::io::ErrorKind::InvalidInput {
            Error::Image {
                path: path.to_path_buf(),
                message: "not a regular file".to_string(),
            }
        } else {
            io(source)
        }
    })?;
    let mut bytes = Vec::new();
    // `take` stops a huge file from being read into memory in full.
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::ImageTooLarge {
            path: path.to_path_buf(),
            message: format!("the file is larger than {MAX_FILE_BYTES} bytes"),
        });
    }
    Ok(bytes)
}

/// Decodes bytes read by `read_photo`. `path` is only used in error messages.
pub fn decode_photo_bytes(bytes: &[u8], path: &Path) -> Result<RgbImage> {
    let image_err = |message: String| Error::Image {
        path: path.to_path_buf(),
        message,
    };

    // A decoder bug on hostile input must not take down the whole engine.
    match catch_unwind(AssertUnwindSafe(|| decode_inner(bytes, path))) {
        Ok(result) => result,
        Err(_) => Err(image_err("the decoder crashed on this file".to_string())),
    }
}

/// A JPEG of the picture, scaled so that its longer side is at most `longest` pixels.
/// Pictures are never enlarged, and each side is at least one pixel.
pub fn make_thumbnail(img: &RgbImage, longest: u32) -> Result<Vec<u8>> {
    let (w, h) = img.dimensions();
    let longest = longest.max(1);
    let side = w.max(h);
    let resized = (side > longest).then(|| {
        let scale = f64::from(longest) / f64::from(side);
        let nw = scaled(w, scale);
        let nh = scaled(h, scale);
        image::imageops::resize(img, nw, nh, FilterType::Triangle)
    });
    let source = resized.as_ref().unwrap_or(img);
    let (sw, sh) = source.dimensions();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, THUMBNAIL_QUALITY)
        .write_image(source.as_raw(), sw, sh, image::ExtendedColorType::Rgb8)
        .map_err(|e| Error::Image {
            path: Path::new("thumbnail").to_path_buf(),
            message: e.to_string(),
        })?;
    Ok(out)
}

fn scaled(side: u32, scale: f64) -> u32 {
    // Truncation is fine here: the value is at most `side` and at least 1.
    ((f64::from(side) * scale).round() as u32).clamp(1, side.max(1))
}

fn decode_inner(bytes: &[u8], path: &Path) -> Result<RgbImage> {
    let image_err = |message: String| Error::Image {
        path: path.to_path_buf(),
        message,
    };

    let format = match image::guess_format(bytes) {
        Ok(
            f @ (ImageFormat::Jpeg
            | ImageFormat::Png
            | ImageFormat::WebP
            | ImageFormat::Gif
            | ImageFormat::Bmp),
        ) => f,
        Ok(other) => return Err(image_err(format!("{other:?} images are not supported"))),
        Err(_) if bytes.is_empty() => return Err(image_err("the file is empty".to_string())),
        Err(_) => return Err(image_err("not a recognised image format".to_string())),
    };
    // The JPEG decoder fills in what it cannot read, so a cut-off file would still
    // "decode" into a half grey picture. Every complete JPEG ends its last scan with EOI.
    if format == ImageFormat::Jpeg && !jpeg_is_complete(bytes) {
        return Err(image_err("the JPEG is truncated".to_string()));
    }
    if format == ImageFormat::Jpeg
        && let Some(reason) = jpeg_too_costly(bytes)
    {
        return Err(Error::ImageTooLarge {
            path: path.to_path_buf(),
            message: reason.to_string(),
        });
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);

    let too_large = |e: &image::ImageError| matches!(e, image::ImageError::Limits(_));
    let convert = |e: image::ImageError| {
        if too_large(&e) {
            Error::ImageTooLarge {
                path: path.to_path_buf(),
                message: e.to_string(),
            }
        } else {
            image_err(e.to_string())
        }
    };

    let mut decoder = reader.into_decoder().map_err(convert)?;
    // Refuse before allocating if the decoded picture would not fit in the budget.
    if decoder.total_bytes() > MAX_ALLOC {
        return Err(Error::ImageTooLarge {
            path: path.to_path_buf(),
            message: format!(
                "{}x{} pixels would need {} bytes",
                decoder.dimensions().0,
                decoder.dimensions().1,
                decoder.total_bytes()
            ),
        });
    }
    // A broken orientation tag is not worth failing the photo for.
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(convert)?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }

    if img.width() == 0 || img.height() == 0 {
        return Err(image_err("the image has no pixels".to_string()));
    }
    Ok(flatten_onto_white(img))
}

/// Composites transparency onto white and drops the alpha channel. The pixels are
/// written over the RGBA buffer itself, so that the picture is never held twice.
fn flatten_onto_white(img: DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.into_rgb8();
    }
    let (w, h) = (img.width(), img.height());
    let mut buf = img.into_rgba8().into_raw();
    for px in 0..(w as usize * h as usize) {
        let (src, dst) = (px * 4, px * 3);
        let a = u32::from(buf[src + 3]);
        for c in 0..3 {
            // Rounded division by 255, as in Pillow's alpha_composite.
            let v = u32::from(buf[src + c]) * a + 255 * (255 - a);
            buf[dst + c] = ((v + 127) / 255) as u8;
        }
    }
    // Each pixel is read before its RGB bytes are written, and those bytes lie at or
    // before the RGBA bytes of the same pixel, so the picture is kept in the front.
    buf.truncate(w as usize * h as usize * 3);
    RgbImage::from_raw(w, h, buf).expect("the buffer has three bytes per pixel")
}

/// Why a JPEG is too costly to decode in time or in memory, or None if it is not. The
/// markers are walked without decoding anything.
fn jpeg_too_costly(bytes: &[u8]) -> Option<&'static str> {
    let walk = walk_jpeg(bytes);
    if walk.progressive && walk.pixels > MAX_PROGRESSIVE_PIXELS {
        return Some("the progressive JPEG is too large to decode safely");
    }
    if walk.scans.saturating_mul(walk.pixels.max(1)) > MAX_JPEG_SCAN_WORK {
        return Some("the JPEG has too many scans to decode in time");
    }
    None
}

/// What the markers of a JPEG say: its scans, its largest picture in pixels, and whether
/// it is progressive. A broken file counts as far as the walk got.
struct JpegWalk {
    scans: u64,
    pixels: u64,
    progressive: bool,
}

fn walk_jpeg(bytes: &[u8]) -> JpegWalk {
    let mut scans = 0u64;
    let mut pixels = 0u64;
    let mut progressive = false;
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        i += 2;
        match marker {
            // Fill bytes come before a marker, and stuffed bytes need no length.
            0xFF => i -= 1,
            0x00 | 0x01 | 0xD0..=0xD8 => {}
            0xD9 => break,
            _ => {
                if i + 2 > bytes.len() {
                    break;
                }
                let len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
                // A frame header: its height, then its width.
                let is_frame =
                    (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
                if is_frame && i + 7 <= bytes.len() {
                    let h = u64::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                    let w = u64::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                    pixels = pixels.max(w * h);
                    // Frames of the progressive kinds (SOF2, SOF6, SOF10, SOF14).
                    progressive |= matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE);
                }
                i += len.max(2);
                if marker == 0xDA {
                    scans += 1;
                    i = skip_entropy_data(bytes, i);
                }
            }
        }
    }
    JpegWalk {
        scans,
        pixels,
        progressive,
    }
}

/// The index of the next marker after the entropy-coded data that starts at `i`. A 0xFF
/// byte inside the data is always followed by 0x00, a restart marker or another 0xFF.
fn skip_entropy_data(bytes: &[u8], mut i: usize) -> usize {
    while i + 1 < bytes.len() {
        if bytes[i] == 0xFF {
            let next = bytes[i + 1];
            if next != 0x00 && !(0xD0..=0xD7).contains(&next) && next != 0xFF {
                return i;
            }
        }
        i += 1;
    }
    bytes.len()
}

/// True if an end-of-image marker follows the last start-of-scan marker.
fn jpeg_is_complete(bytes: &[u8]) -> bool {
    let last_scan = bytes.windows(2).rposition(|w| w == [0xff, 0xda]);
    let last_end = bytes.windows(2).rposition(|w| w == [0xff, 0xd9]);
    matches!((last_scan, last_end), (Some(scan), Some(end)) if end > scan)
}
