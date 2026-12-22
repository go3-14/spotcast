//! Turns one text box into the recogniser's input, and the recogniser's output into text
//! (CTC greedy decoding). Both are plain functions so they can be tested without a model.

use image::RgbImage;

use super::geometry::{Quad, dist};

/// The height the recogniser was trained on. Every crop is scaled to this height.
pub(crate) const REC_HEIGHT: u32 = 48;

/// The widest crop sent to the recogniser. A wider line is squeezed to this width, which
/// keeps the input size and the time for one line bounded.
pub(crate) const MAX_REC_WIDTH: u32 = 3200;

/// Lines whose mean character confidence is below this are dropped. Half is the point at
/// which the recogniser's best guess is no better than a coin toss.
pub(crate) const MIN_CONFIDENCE: f32 = 0.5;

/// The size of one crop after scaling to `REC_HEIGHT`, and whether it was turned by 90
/// degrees first. A box taller than 1.5 times its width is standing text, so it is turned
/// to read along the line, as PaddleOCR does.
pub(crate) fn rec_shape(quad: &Quad) -> (u32, u32, bool) {
    let width = dist(quad[0], quad[1]).max(1e-3);
    let height = dist(quad[0], quad[3]).max(1e-3);
    let rotated = height > 1.5 * width;
    let ratio = if rotated {
        height / width
    } else {
        width / height
    };
    let out_w = ((REC_HEIGHT as f32 * ratio).ceil() as u32).clamp(1, MAX_REC_WIDTH);
    (out_w, REC_HEIGHT, rotated)
}

/// The crop as recogniser input: channels in blue, green, red order, each value
/// `(x / 255 - 0.5) / 0.5`, laid out as one plane per channel. The crop is sampled
/// bilinearly straight from the picture, so it is scaled and cut in one step.
pub(crate) fn crop_tensor(
    img: &RgbImage,
    quad: &Quad,
    out_w: u32,
    out_h: u32,
    rotated: bool,
) -> Vec<f32> {
    let (ow, oh) = (out_w as usize, out_h as usize);
    let mut data = vec![0f32; 3 * ow * oh];
    let (q0, q1, q3) = (quad[0], quad[1], quad[3]);
    let (e1x, e1y) = (q1.x - q0.x, q1.y - q0.y);
    let (e3x, e3y) = (q3.x - q0.x, q3.y - q0.y);
    for y in 0..oh {
        let ty = (y as f32 + 0.5) / out_h as f32;
        for x in 0..ow {
            let tx = (x as f32 + 0.5) / out_w as f32;
            // Rotated crops read the box's height along the output's width. For a turn
            // of 90 degrees counter-clockwise (numpy's rot90), output row y maps to the
            // box's width from the far end, and output column x to its height.
            let (a, b) = if rotated { (1.0 - ty, tx) } else { (tx, ty) };
            let px = q0.x + e1x * a + e3x * b;
            let py = q0.y + e1y * a + e3y * b;
            let [r, g, b_] = sample(img, px, py);
            let i = y * ow + x;
            data[i] = (b_ / 255.0 - 0.5) / 0.5;
            data[ow * oh + i] = (g / 255.0 - 0.5) / 0.5;
            data[2 * ow * oh + i] = (r / 255.0 - 0.5) / 0.5;
        }
    }
    data
}

/// Bilinear sample of an RGB picture at a point given in pixel-corner coordinates, with
/// the edge pixels repeated outside the picture.
fn sample(img: &RgbImage, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = img.dimensions();
    let fx = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (fx.floor() as u32, fy.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let p = |px: u32, py: u32| img.get_pixel(px, py).0;
    let (p00, p10, p01, p11) = (p(x0, y0), p(x1, y0), p(x0, y1), p(x1, y1));
    let mut out = [0f32; 3];
    for c in 0..3 {
        let top = f32::from(p00[c]) * (1.0 - tx) + f32::from(p10[c]) * tx;
        let bottom = f32::from(p01[c]) * (1.0 - tx) + f32::from(p11[c]) * tx;
        out[c] = top * (1.0 - ty) + bottom * ty;
    }
    out
}

/// What the greedy decoder found in one line.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Decoded {
    pub text: String,
    /// Mean of the probability of each character kept. Zero when nothing was kept.
    pub confidence: f32,
}

/// CTC greedy decoding. `logits` is `steps` rows of `classes` values. Class 0 is the blank,
/// classes `1..=dict.len()` are the characters in order, and the last class is a space.
/// A repeated class with no blank between is one character. When `probabilities` is set
/// the values are already probabilities; otherwise they are logits and softmax is applied
/// to the best class only.
pub(crate) fn ctc_greedy(
    logits: &[f32],
    steps: usize,
    classes: usize,
    dict: &[String],
    probabilities: bool,
) -> Decoded {
    let space = dict.len() + 1;
    let mut text = String::new();
    let mut sum = 0.0f32;
    let mut kept = 0usize;
    let mut prev = 0usize;
    for t in 0..steps {
        let row = &logits[t * classes..(t + 1) * classes];
        let (mut best, mut best_value) = (0usize, f32::MIN);
        for (c, &v) in row.iter().enumerate() {
            if v > best_value {
                best = c;
                best_value = v;
            }
        }
        if best != 0 && best != prev {
            if best <= dict.len() {
                text.push_str(&dict[best - 1]);
            } else if best == space {
                text.push(' ');
            }
            sum += if probabilities {
                best_value
            } else {
                let norm: f32 = row.iter().map(|&v| (v - best_value).exp()).sum();
                1.0 / norm
            };
            kept += 1;
        }
        prev = best;
    }
    Decoded {
        text,
        confidence: if kept == 0 { 0.0 } else { sum / kept as f32 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn dict(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// Logits that put a strong score on each class in `path`, one class per step.
    fn path_logits(path: &[usize], classes: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for &c in path {
            for k in 0..classes {
                out.push(if k == c { 8.0 } else { 0.0 });
            }
        }
        out
    }

    #[test]
    fn repeats_collapse_and_blanks_separate_them() {
        // Classes: 0 blank, 1 'a', 2 'b', 3 space (dict has two items).
        let d = dict(&["a", "b"]);
        let logits = path_logits(&[1, 1, 0, 1, 2, 2, 0, 3, 3], 4);
        let out = ctc_greedy(&logits, 9, 4, &d, false);
        // a, (repeat), blank, a again, b, (repeat), blank, space, (repeat).
        assert_eq!(out.text, "aab ");
    }

    #[test]
    fn all_blank_gives_empty_text_and_zero_confidence() {
        let d = dict(&["a"]);
        let logits = path_logits(&[0, 0, 0], 3);
        let out = ctc_greedy(&logits, 3, 3, &d, false);
        assert_eq!(out.text, "");
        assert_eq!(out.confidence, 0.0);
    }

    #[test]
    fn logits_give_a_confidence_near_one_for_a_clear_peak() {
        let d = dict(&["a"]);
        let logits = path_logits(&[1], 3);
        let out = ctc_greedy(&logits, 1, 3, &d, false);
        assert!(out.confidence > 0.99, "{}", out.confidence);
    }

    #[test]
    fn probabilities_are_used_as_they_are() {
        let d = dict(&["a", "b"]);
        // Step 1 picks 'a' with 0.6, step 2 picks 'b' with 0.4.
        let logits = vec![0.1, 0.6, 0.2, 0.1, 0.2, 0.2, 0.4, 0.2];
        let out = ctc_greedy(&logits, 2, 4, &d, true);
        assert_eq!(out.text, "ab");
        assert!((out.confidence - 0.5).abs() < 1e-6);
    }

    #[test]
    fn the_last_class_is_a_space_and_the_character_list_is_not_shifted() {
        // The first real character is class 1, so class 2 must be the second item.
        let d = dict(&["x", "y", "z"]);
        let out = ctc_greedy(&path_logits(&[2, 4], 5), 2, 5, &d, false);
        assert_eq!(out.text, "y ");
    }

    #[test]
    fn rec_shape_keeps_the_ratio_and_caps_the_width() {
        let wide = [
            super::super::geometry::Point { x: 0.0, y: 0.0 },
            super::super::geometry::Point { x: 1000.0, y: 0.0 },
            super::super::geometry::Point { x: 1000.0, y: 20.0 },
            super::super::geometry::Point { x: 0.0, y: 20.0 },
        ];
        assert_eq!(rec_shape(&wide), (2400, 48, false));
        let mut huge = wide;
        huge[1].x = 100_000.0;
        huge[2].x = 100_000.0;
        assert_eq!(rec_shape(&huge).0, MAX_REC_WIDTH);
    }

    #[test]
    fn standing_text_is_turned() {
        let p = |x: f32, y: f32| super::super::geometry::Point { x, y };
        let standing = [p(0.0, 0.0), p(10.0, 0.0), p(10.0, 40.0), p(0.0, 40.0)];
        let (w, h, rotated) = rec_shape(&standing);
        assert!(rotated);
        assert_eq!((w, h), (192, 48));
    }

    #[test]
    fn a_degenerate_box_still_gives_a_valid_size() {
        let p = |x: f32, y: f32| super::super::geometry::Point { x, y };
        let flat = [p(5.0, 5.0), p(5.0, 5.0), p(5.0, 5.0), p(5.0, 5.0)];
        let (w, h, _) = rec_shape(&flat);
        assert!((1..=MAX_REC_WIDTH).contains(&w));
        assert_eq!(h, 48);
    }

    #[test]
    fn crop_is_in_blue_green_red_order_and_normalised() {
        // A picture of pure red: the red plane should be 1.0, the others -1.0.
        let img = RgbImage::from_pixel(8, 4, Rgb([255, 0, 0]));
        let quad = [
            super::super::geometry::Point { x: 0.0, y: 0.0 },
            super::super::geometry::Point { x: 8.0, y: 0.0 },
            super::super::geometry::Point { x: 8.0, y: 4.0 },
            super::super::geometry::Point { x: 0.0, y: 4.0 },
        ];
        let data = crop_tensor(&img, &quad, 4, 2, false);
        let plane = 4 * 2;
        assert!((data[0] + 1.0).abs() < 1e-5, "blue {}", data[0]);
        assert!((data[plane] + 1.0).abs() < 1e-5, "green {}", data[plane]);
        assert!(
            (data[2 * plane] - 1.0).abs() < 1e-5,
            "red {}",
            data[2 * plane]
        );
    }

    #[test]
    fn a_crop_outside_the_picture_repeats_the_edge() {
        let img = RgbImage::from_pixel(4, 4, Rgb([0, 255, 0]));
        let p = |x: f32, y: f32| super::super::geometry::Point { x, y };
        let quad = [
            p(-50.0, -50.0),
            p(-40.0, -50.0),
            p(-40.0, -40.0),
            p(-50.0, -40.0),
        ];
        let data = crop_tensor(&img, &quad, 2, 2, false);
        assert!(data.iter().all(|v| v.is_finite()));
        assert!((data[4] - 1.0).abs() < 1e-5, "green plane {}", data[4]);
    }

    #[test]
    fn a_huge_crop_request_is_bounded_by_the_output_size() {
        // The output is what the caller asks for, so memory follows rec_shape.
        let img = RgbImage::from_pixel(2, 2, Rgb([1, 2, 3]));
        let p = |x: f32, y: f32| super::super::geometry::Point { x, y };
        let quad = [p(0.0, 0.0), p(2.0, 0.0), p(2.0, 2.0), p(0.0, 2.0)];
        let (w, h, rot) = rec_shape(&quad);
        let data = crop_tensor(&img, &quad, w, h, rot);
        assert_eq!(data.len(), 3 * (w as usize) * (h as usize));
    }
}
