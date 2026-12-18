use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::RgbImage;

use crate::PhotoModel;
use crate::error::{Error, Result};

/// Side of the square input both models take.
pub const INPUT_SIZE: u32 = 224;

/// How a model wants its pictures prepared. Values come from each repo's
/// preprocessor_config.json.
struct Recipe {
    /// Resize so the short side equals `INPUT_SIZE` and centre-crop, instead of
    /// squashing to a square.
    keep_aspect: bool,
    filter: FilterType,
    mean: [f32; 3],
    std: [f32; 3],
}

fn recipe(model: PhotoModel) -> Recipe {
    match model {
        PhotoModel::ClipVitB32 => Recipe {
            keep_aspect: true,
            // Pillow BICUBIC is the a = -0.5 cubic, which is Catmull-Rom.
            filter: FilterType::CatmullRom,
            mean: [0.481_454_66, 0.457_827_5, 0.408_210_73],
            std: [0.268_629_54, 0.261_302_6, 0.275_777_1],
        },
        PhotoModel::Siglip2B16 => Recipe {
            keep_aspect: false,
            filter: FilterType::Bilinear,
            mean: [0.5; 3],
            std: [0.5; 3],
        },
    }
}

/// Longest side over shortest side that is resized as is. A thinner picture is
/// centre-cropped to this ratio first: only its middle square survives the final
/// crop anyway, and without the bound a 30000x1 picture would need a 6.7 million
/// pixel wide intermediate (about 4.5 GB) at 224 pixels high.
pub const MAX_ASPECT: u32 = 64;

/// What to do to a picture of a given size, as plain numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The part of the source that is resized: offset and size.
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
    /// Size after resizing, before the final 224x224 crop.
    pub new_w: u32,
    pub new_h: u32,
}

/// All arithmetic is in u64 and every result fits u32: sizes of at most `u32::MAX`
/// times 224 stay far below `u64::MAX`, and the outputs are at most
/// `224 * MAX_ASPECT` (kept-aspect case) or 224 (squashed case), or the cropped source
/// size. Needs `w` and `h` above zero.
pub(crate) fn plan(keep_aspect: bool, w: u32, h: u32) -> Plan {
    let side = u64::from(INPUT_SIZE);
    if !keep_aspect {
        return Plan {
            crop_x: 0,
            crop_y: 0,
            crop_w: w,
            crop_h: h,
            new_w: INPUT_SIZE,
            new_h: INPUT_SIZE,
        };
    }
    let (w64, h64) = (u64::from(w), u64::from(h));
    let (short, long) = (w64.min(h64), w64.max(h64));
    let kept_long = long.min(short * u64::from(MAX_ASPECT));
    let (crop_w, crop_h) = if w64 >= h64 {
        (kept_long, h64)
    } else {
        (w64, kept_long)
    };
    // Same integer arithmetic as transformers' get_resize_output_image_size.
    let new_long = (side * kept_long / short).max(1);
    let (new_w, new_h) = if w64 <= h64 {
        (side, new_long)
    } else {
        (new_long, side)
    };
    Plan {
        crop_x: ((w64 - crop_w) / 2) as u32,
        crop_y: ((h64 - crop_h) / 2) as u32,
        crop_w: crop_w as u32,
        crop_h: crop_h as u32,
        new_w: new_w as u32,
        new_h: new_h as u32,
    }
}

/// Turns a picture into the model's input: planar RGB, `3 * 224 * 224` numbers.
pub fn preprocess_image(model: PhotoModel, img: &RgbImage) -> Result<Vec<f32>> {
    let recipe = recipe(model);
    let (w, h) = img.dimensions();
    let fail = |message: String| Error::Image {
        path: "<in memory>".into(),
        message,
    };
    if w == 0 || h == 0 {
        return Err(fail("the image has no pixels".to_string()));
    }

    let plan = plan(recipe.keep_aspect, w, h);
    let (new_w, new_h) = (plan.new_w, plan.new_h);
    let mut pixels;
    let (w, h) = (plan.crop_w, plan.crop_h);
    if (plan.crop_w, plan.crop_h) == img.dimensions() {
        pixels = img.as_raw().clone();
    } else {
        // Extremely thin picture: keep only the central part that can reach the output.
        let row_bytes = plan.crop_w as usize * 3;
        let stride = img.width() as usize * 3;
        pixels = Vec::with_capacity(row_bytes * plan.crop_h as usize);
        for y in 0..plan.crop_h as usize {
            let start = (plan.crop_y as usize + y) * stride + plan.crop_x as usize * 3;
            pixels.extend_from_slice(&img.as_raw()[start..start + row_bytes]);
        }
    }

    // Pillow resizes the width first and then the height, rounding to 8 bits in
    // between. fast_image_resize would do the height first, which differs at sharp
    // edges (up to 22 grey levels on a test picture), so each pass is run on its own.
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(recipe.filter));
    let mut resizer = Resizer::new();
    let mut width = w;
    if new_w != w {
        let src =
            Image::from_vec_u8(w, h, pixels, PixelType::U8x3).map_err(|e| fail(e.to_string()))?;
        let mut dst = Image::new(new_w, h, PixelType::U8x3);
        resizer
            .resize(&src, &mut dst, &options)
            .map_err(|e| fail(e.to_string()))?;
        pixels = dst.into_vec();
        width = new_w;
    }
    if new_h != h {
        let src = Image::from_vec_u8(width, h, pixels, PixelType::U8x3)
            .map_err(|e| fail(e.to_string()))?;
        let mut dst = Image::new(width, new_h, PixelType::U8x3);
        resizer
            .resize(&src, &mut dst, &options)
            .map_err(|e| fail(e.to_string()))?;
        pixels = dst.into_vec();
    }
    let resized = pixels;

    // Centre crop; the offsets round down like transformers' center_crop.
    let left = ((new_w - INPUT_SIZE) / 2) as usize;
    let top = ((new_h - INPUT_SIZE) / 2) as usize;
    let side = INPUT_SIZE as usize;
    let stride = new_w as usize * 3;

    let mut out = vec![0f32; 3 * side * side];
    for y in 0..side {
        let row = &resized[(top + y) * stride + left * 3..][..side * 3];
        for (x, px) in row.as_chunks::<3>().0.iter().enumerate() {
            for c in 0..3 {
                // Rescale in f64 then narrow, then normalise in f32: the order transformers uses.
                let v = (f64::from(px[c]) * (1.0 / 255.0)) as f32;
                out[c * side * side + y * side + x] = (v - recipe.mean[c]) / recipe.std[c];
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_pictures_are_not_cropped() {
        // Same numbers as before the bound existed.
        let p = plan(true, 640, 400);
        assert_eq!((p.crop_x, p.crop_y, p.crop_w, p.crop_h), (0, 0, 640, 400));
        assert_eq!((p.new_w, p.new_h), (358, 224)); // int(224 * 640 / 400)
        let p = plan(true, 1000, 48);
        assert_eq!(
            (p.crop_w, p.crop_h, p.new_w, p.new_h),
            (1000, 48, 4666, 224)
        );
        // Exactly at the ratio is still untouched.
        let p = plan(true, 64 * 10, 10);
        assert_eq!((p.crop_w, p.crop_h), (640, 10));
        assert_eq!(plan(false, 123, 45).crop_w, 123);
    }

    #[test]
    fn thin_pictures_are_cropped_to_the_ratio_and_stay_small() {
        let limit = u64::from(INPUT_SIZE) * u64::from(MAX_ASPECT);
        for (w, h) in [
            (30_000, 1),
            (1, 30_000),
            (30_000, 2),
            (2, 30_000),
            (30_000, 468),
            (u32::MAX, 1),
            (1, u32::MAX),
            (u32::MAX, u32::MAX),
            (u32::MAX, 3),
        ] {
            let p = plan(true, w, h);
            assert!(u64::from(p.new_w.max(p.new_h)) <= limit, "{w}x{h}: {p:?}");
            assert!(
                p.new_w >= INPUT_SIZE && p.new_h >= INPUT_SIZE,
                "{w}x{h}: {p:?}"
            );
            assert!(
                p.crop_x + p.crop_w <= w && p.crop_y + p.crop_h <= h,
                "{w}x{h}: {p:?}"
            );
            // Worst intermediate: the first pass keeps the cropped height.
            let bytes = u64::from(p.new_w) * u64::from(p.crop_h) * 3;
            let bytes2 = u64::from(p.crop_w) * u64::from(p.new_h) * 3;
            if w.max(h) <= 30_000 {
                assert!(bytes.max(bytes2) < 100 << 20, "{w}x{h}: {bytes} {bytes2}");
            }
            // The kept strip is centred.
            if w > h {
                assert_eq!(p.crop_x, (w - p.crop_w) / 2);
            }
        }
        let p = plan(true, 30_000, 1);
        assert_eq!((p.crop_w, p.crop_h, p.new_w, p.new_h), (64, 1, 14_336, 224));
        assert_eq!(p.crop_x, (30_000 - 64) / 2);
    }

    #[test]
    fn extreme_pictures_give_finite_output_of_the_right_length() {
        for model in [PhotoModel::ClipVitB32, PhotoModel::Siglip2B16] {
            for (w, h) in [(30_000, 1), (1, 30_000), (30_000, 2), (2, 30_000), (1, 1)] {
                let img = RgbImage::from_fn(w, h, |x, y| {
                    image::Rgb([(x % 251) as u8, (y % 241) as u8, 128])
                });
                let out = preprocess_image(model, &img).unwrap();
                assert_eq!(out.len(), 3 * 224 * 224, "{model} {w}x{h}");
                assert!(out.iter().all(|v| v.is_finite()), "{model} {w}x{h}");
            }
        }
    }

    #[test]
    fn empty_pictures_are_an_error() {
        assert!(preprocess_image(PhotoModel::ClipVitB32, &RgbImage::new(0, 5)).is_err());
    }
}
