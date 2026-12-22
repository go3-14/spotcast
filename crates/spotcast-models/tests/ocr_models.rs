//! Checks the OCR reader on real models. A model that is not on disk is skipped with a
//! message, so this runs cleanly in CI, which has no models. Models are never downloaded
//! here: run `eval/run_ocr_benchmark.sh` once, then point SPOTCAST_MODELS_DIR at its
//! `eval/data/ocr/models` folder to run these.

use std::collections::BTreeMap;
use std::path::PathBuf;

use image::{Rgb, RgbImage};
use spotcast_models::{ModelStore, OcrModel, OcrReader};

const MODELS: [OcrModel; 2] = [OcrModel::PpOcrV6Tiny, OcrModel::PpOcrV6Small];

fn reader(model: OcrModel) -> Option<OcrReader> {
    let store = ModelStore::default_location().ok()?;
    let Some(files) = store.installed_ocr(model) else {
        eprintln!("skipped {model}: its files are not on disk");
        return None;
    };
    Some(OcrReader::load(&files, 2).unwrap())
}

#[test]
fn odd_shapes_and_blank_pictures_read_without_panic() {
    for model in MODELS {
        let Some(mut reader) = reader(model) else {
            continue;
        };
        for (w, h) in [(1, 1), (2, 300), (3000, 4), (40, 2000), (64, 64)] {
            let blank = RgbImage::from_pixel(w, h, Rgb([255, 255, 255]));
            let text = reader.read(&blank).unwrap();
            assert!(
                text.is_empty(),
                "{model} {w}x{h} read {text:?} from a blank picture"
            );
        }
        // Noise must not panic either; its text is not checked.
        let mut noisy = RgbImage::new(500, 120);
        for (i, px) in noisy.pixels_mut().enumerate() {
            let v = (i.wrapping_mul(2_654_435_761) >> 13) as u8;
            *px = Rgb([v, v.wrapping_add(90), v.wrapping_mul(3)]);
        }
        reader.read(&noisy).unwrap();
    }
}

/// Turns the picture by `degrees` about its centre, keeping its size, with white outside.
/// Each output pixel samples the source with bilinear interpolation.
fn rotate(img: &RgbImage, degrees: f32) -> RgbImage {
    let (w, h) = img.dimensions();
    let (cx, cy) = ((w as f32 - 1.0) / 2.0, (h as f32 - 1.0) / 2.0);
    let (s, c) = (-degrees.to_radians()).sin_cos();
    let mut out = RgbImage::from_pixel(w, h, Rgb([255, 255, 255]));
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (x as f32 - cx, y as f32 - cy);
            let sx = cx + dx * c - dy * s;
            let sy = cy + dx * s + dy * c;
            if sx < 0.0 || sy < 0.0 || sx > (w - 1) as f32 || sy > (h - 1) as f32 {
                continue;
            }
            let (x0, y0) = (sx.floor() as u32, sy.floor() as u32);
            let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
            let (tx, ty) = (sx - x0 as f32, sy - y0 as f32);
            let mut v = [0f32; 3];
            for (k, slot) in v.iter_mut().enumerate() {
                let p = |px: u32, py: u32| f32::from(img.get_pixel(px, py).0[k]);
                let top = p(x0, y0) * (1.0 - tx) + p(x1, y0) * tx;
                let bottom = p(x0, y1) * (1.0 - tx) + p(x1, y1) * tx;
                *slot = top * (1.0 - ty) + bottom * ty;
            }
            out.put_pixel(x, y, Rgb([v[0] as u8, v[1] as u8, v[2] as u8]));
        }
    }
    out
}

/// Words with their counts, so that the same words in another order compare equal.
fn words(text: &str) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for w in text.split_whitespace() {
        *out.entry(w.to_lowercase()).or_insert(0) += 1;
    }
    out
}

#[test]
fn a_slightly_rotated_line_reads_the_same_as_the_straight_one() {
    // One line of body text from the first benchmark screen, when it has been generated.
    let page = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../eval/data/ocr/screens/screen-000.png");
    if !page.exists() {
        eprintln!(
            "skipped the rotation check: {} is not there",
            page.display()
        );
        return;
    }
    let full = image::open(&page).unwrap().to_rgb8();
    // Pad the line with white, so that turning it by 5 degrees keeps its ends in the picture.
    let crop = image::imageops::crop_imm(&full, 258, 67, 400, 22).to_image();
    let mut line =
        RgbImage::from_pixel(crop.width() + 80, crop.height() + 60, Rgb([255, 255, 255]));
    image::imageops::replace(&mut line, &crop, 40, 30);
    for model in MODELS {
        let Some(mut reader) = reader(model) else {
            continue;
        };
        let straight = reader.read(&line).unwrap();
        assert!(
            !straight.is_empty(),
            "{model}: the straight line gave no text"
        );
        for degrees in [-5.0f32, -2.5, 2.5, 5.0] {
            let turned = reader.read(&rotate(&line, degrees)).unwrap();
            // Words at the ends may turn out of the crop, so the check is an overlap, not equality.
            let (a, b) = (words(&turned), words(&straight));
            let shared: usize = a
                .iter()
                .map(|(w, n)| (*n).min(*b.get(w).unwrap_or(&0)))
                .sum();
            let total = a.values().sum::<usize>().max(b.values().sum::<usize>());
            let overlap = shared as f32 / total as f32;
            eprintln!("{model} {degrees:+} degrees: overlap {overlap:.2}: {turned:?}");
            assert!(
                overlap >= 0.8,
                "{model} at {degrees} degrees: {turned:?} against {straight:?}"
            );
        }
    }
}
