use std::fs::File;
use std::io::{Cursor, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits, RgbImage};

use crate::error::{Error, Result};

/// JPEG quality of thumbnails.
pub const THUMBNAIL_QUALITY: u8 = 80;

/// Largest width or height accepted, in pixels.
pub const MAX_DIMENSION: u32 = 30_000;
/// Largest file read, in bytes.
pub const MAX_FILE_BYTES: u64 = 512 << 20;
/// Largest amount of memory the decoder may allocate, in bytes.
pub const MAX_ALLOC: u64 = 1 << 30;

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
    let file = File::open(path).map_err(io)?;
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

/// Composites transparency onto white and drops the alpha channel.
fn flatten_onto_white(img: DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.into_rgb8();
    }
    let rgba = img.into_rgba8();
    let (w, h) = rgba.dimensions();
    let mut out = RgbImage::new(w, h);
    for (src, dst) in rgba.pixels().zip(out.pixels_mut()) {
        let a = u32::from(src[3]);
        for c in 0..3 {
            // Rounded division by 255, as in Pillow's alpha_composite.
            let v = u32::from(src[c]) * a + 255 * (255 - a);
            dst[c] = ((v + 127) / 255) as u8;
        }
    }
    out
}

/// True if an end-of-image marker follows the last start-of-scan marker.
fn jpeg_is_complete(bytes: &[u8]) -> bool {
    let last_scan = bytes.windows(2).rposition(|w| w == [0xff, 0xda]);
    let last_end = bytes.windows(2).rposition(|w| w == [0xff, 0xd9]);
    matches!((last_scan, last_end), (Some(scan), Some(end)) if end > scan)
}
