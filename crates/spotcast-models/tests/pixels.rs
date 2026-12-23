//! The picture preprocessing must match the Python reference (Pillow plus the Hugging Face
//! processors). This is the check that catches a silent mistake: nothing crashes when
//! the pixels are slightly wrong, search just gets worse.

mod common;

use common::{fixture, floats, key, reference};
use spotcast_models::{INPUT_SIZE, PhotoModel, decode_photo, preprocess_image};

/// The allowed differences, in normalised units: (largest single difference, mean difference).
///
/// One grey level of 8-bit rounding is 1/255/std = 0.0150 for CLIP (smallest std 0.2613)
/// and 1/255/0.5 = 0.0078 for SigLIP2, so the first number allows exactly one grey level
/// anywhere, which is what fixed-point rounding in two different resize libraries can
/// cause. It is far below the 18 to 22 grey levels a wrong resize order gave. The mean
/// allows about 0.4 of a grey level on average; the measured means are below 0.002.
fn tolerances(model: PhotoModel) -> (f32, f32) {
    match model {
        PhotoModel::ClipVitB32 => (0.0151, 0.003),
        PhotoModel::Siglip2B16 => (0.0079, 0.003),
    }
}

#[test]
fn preprocessed_pixels_match_the_reference() {
    let reference = reference();
    let names = reference["images"].as_array().unwrap();
    let step = reference["sample_step"].as_u64().unwrap() as usize;
    let mut failures = Vec::new();

    for model in [PhotoModel::ClipVitB32, PhotoModel::Siglip2B16] {
        let section = &reference["models"][key(model)]["image"];
        let ys: Vec<usize> = section["sample_ys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as usize)
            .collect();
        assert_eq!(ys[1] - ys[0], step);
        let (max_allowed, mean_allowed) = tolerances(model);

        for name in names {
            let name = name.as_str().unwrap();
            let expected = &section["images"][name];
            let sample = floats(&expected["sample"]);
            let decoded = decode_photo(&fixture(name)).unwrap();
            assert_eq!(
                decoded.width as u64,
                expected["size"][0].as_u64().unwrap(),
                "{name}: decoded width differs from the reference (orientation?)"
            );
            assert_eq!(
                decoded.height as u64,
                expected["size"][1].as_u64().unwrap(),
                "{name}"
            );

            let pixels = preprocess_image(model, &decoded.image).unwrap();
            let side = INPUT_SIZE as usize;
            assert_eq!(pixels.len(), 3 * side * side);

            let mut max = 0f32;
            let mut sum = 0f64;
            let mut i = 0;
            for c in 0..3 {
                for &y in &ys {
                    for &x in &ys {
                        let d = (pixels[c * side * side + y * side + x] - sample[i]).abs();
                        max = max.max(d);
                        sum += f64::from(d);
                        i += 1;
                    }
                }
            }
            assert_eq!(i, sample.len());
            let mean = (sum / i as f64) as f32;

            // Whole-picture channel means catch shifts the sample could miss.
            let ref_means = floats(&expected["channel_mean"]);
            let mut mean_shift = 0f32;
            for c in 0..3 {
                let m = pixels[c * side * side..(c + 1) * side * side]
                    .iter()
                    .sum::<f32>()
                    / (side * side) as f32;
                mean_shift = mean_shift.max((m - ref_means[c]).abs());
            }

            println!(
                "{:8} {:16} max abs diff {:.5}  mean abs diff {:.6}  channel-mean shift {:.6}",
                key(model),
                name,
                max,
                mean,
                mean_shift
            );
            if max > max_allowed || mean > mean_allowed || mean_shift > 0.002 {
                failures.push(format!(
                    "{} {name}: max {max:.5}, mean {mean:.6}, channel-mean shift {mean_shift:.6}",
                    key(model)
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "pixels differ from the reference:\n{}",
        failures.join("\n")
    );
}
