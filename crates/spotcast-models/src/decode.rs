use std::fs::File;
use std::io::{Cursor, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage};

use crate::error::{Error, Result};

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
    let image_err = |message: String| Error::Image {
        path: path.to_path_buf(),
        message,
    };

    // A decoder bug on hostile input must not take down the whole engine.
    match catch_unwind(AssertUnwindSafe(|| decode_inner(path))) {
        Ok(result) => result,
        Err(_) => Err(image_err("the decoder crashed on this file".to_string())),
    }
}

fn decode_inner(path: &Path) -> Result<RgbImage> {
    let image_err = |message: String| Error::Image {
        path: path.to_path_buf(),
        message,
    };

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

    let format = match image::guess_format(&bytes) {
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
    if format == ImageFormat::Jpeg && !jpeg_is_complete(&bytes) {
        return Err(image_err("the JPEG is truncated".to_string()));
    }
    let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);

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
