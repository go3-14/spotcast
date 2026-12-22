//! Text box finding on the detector's probability map (the DB method, as PaddleOCR does
//! it), without OpenCV: threshold, connected components, a rotated rectangle per
//! component, a score check, unclipping, and mapping back to the picture.

use super::geometry::{Point, Quad, dist, min_area_rect};

/// The longer side of the picture the detector sees, at most. Larger pictures are scaled
/// down to this: the detector was trained on pictures of this size, and the memory and
/// time for one picture stay bounded. 1920 keeps a line of 12 px text readable in a
/// 4000 px wide screenshot, which is the case that matters most here.
pub(crate) const MAX_SIDE: f32 = 1920.0;

/// Pictures whose longer side is below this are scaled up, so small text is big enough
/// for the detector. Scaling up is capped at 2 times, so a 20 px picture is not blown up
/// into a huge blurry one.
pub(crate) const MIN_SIDE: f32 = 960.0;
pub(crate) const MAX_UPSCALE: f32 = 2.0;

/// Boxes kept per picture after sorting by score. A page of dense text has a few hundred
/// lines; more than this is noise or an attack, so the weakest are dropped.
pub(crate) const MAX_BOXES: usize = 1000;

/// A box thinner than this many picture pixels is dropped.
pub(crate) const MIN_BOX_SIDE: f32 = 3.0;

/// The detector's input size for a picture: both sides rounded to multiples of 32 (the
/// network downsamples by 32), after scaling the longer side into the range above.
pub(crate) fn det_size(w: u32, h: u32) -> (u32, u32) {
    let long = w.max(h) as f32;
    let scale = if long > MAX_SIDE {
        MAX_SIDE / long
    } else if long < MIN_SIDE {
        (MIN_SIDE / long).min(MAX_UPSCALE)
    } else {
        1.0
    };
    let round = |v: u32| {
        let scaled = v as f32 * scale;
        ((scaled / 32.0).round() as u32 * 32).max(32)
    };
    (round(w), round(h))
}

/// The settings of the DB postprocess, from the detector's inference.yml.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DetParams {
    /// Map values above this are text.
    pub thresh: f32,
    /// A component whose mean map value is below this is not a box.
    pub box_thresh: f32,
    pub unclip_ratio: f32,
    /// Components looked at, at most. The rest of the map is ignored.
    pub max_candidates: usize,
}

/// Whether a map value is text. NaN is not.
fn above(value: f32, thresh: f32) -> bool {
    value > thresh
}

/// Boxes in picture coordinates, strongest first, for a `mw` x `mh` map that was made from
/// a picture of `img_w` x `img_h`. Every corner is inside the picture.
pub(crate) fn boxes_from_map(
    map: &[f32],
    mw: usize,
    mh: usize,
    params: &DetParams,
    img_w: u32,
    img_h: u32,
) -> Vec<Quad> {
    let sx = img_w as f32 / mw as f32;
    let sy = img_h as f32 / mh as f32;
    // Corners are pixel-edge coordinates: pixel i covers [i, i + 1), so a component's index
    // centres are shifted by half a pixel, and corners may reach the full width and height.
    let max_x = img_w as f32;
    let max_y = img_h as f32;

    let mut visited = vec![false; mw * mh];
    let mut stack: Vec<usize> = Vec::new();
    let mut points: Vec<Point> = Vec::new();
    let mut found: Vec<(f32, Quad)> = Vec::new();

    for start in 0..mw * mh {
        if found.len() >= params.max_candidates.max(1) {
            break;
        }
        if visited[start] || !above(map[start], params.thresh) {
            continue;
        }
        // Flood fill with 8 neighbours, collecting the component's pixels and score.
        points.clear();
        stack.clear();
        stack.push(start);
        visited[start] = true;
        let mut score_sum = 0.0f64;
        while let Some(i) = stack.pop() {
            let (x, y) = (i % mw, i / mw);
            points.push(Point {
                x: x as f32,
                y: y as f32,
            });
            score_sum += f64::from(map[i]);
            for ny in y.saturating_sub(1)..=(y + 1).min(mh - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(mw - 1) {
                    let j = ny * mw + nx;
                    if !visited[j] && above(map[j], params.thresh) {
                        visited[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        let score = (score_sum / points.len() as f64) as f32;
        if score < params.box_thresh {
            continue;
        }
        let Some(mut rect) = min_area_rect(&points) else {
            continue;
        };
        // Pixel centres are one pixel apart, so a run of n pixels is n pixels wide.
        rect.w += 1.0;
        rect.h += 1.0;
        let grown = rect.unclip(params.unclip_ratio).corners();
        let quad: Quad = grown.map(|p| Point {
            x: ((p.x + 0.5) * sx).clamp(0.0, max_x),
            y: ((p.y + 0.5) * sy).clamp(0.0, max_y),
        });
        let side = dist(quad[0], quad[1]).min(dist(quad[0], quad[3]));
        if side < MIN_BOX_SIDE {
            continue;
        }
        found.push((score, quad));
    }

    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found.truncate(MAX_BOXES);
    found.into_iter().map(|(_, quad)| quad).collect()
}

#[cfg(test)]
mod tests {
    use super::super::geometry::bounds;
    use super::*;

    const PARAMS: DetParams = DetParams {
        thresh: 0.2,
        box_thresh: 0.45,
        unclip_ratio: 1.4,
        max_candidates: 3000,
    };

    /// A map with rectangles of the given (x, y, w, h), each at value `v`.
    fn map_with(mw: usize, mh: usize, rects: &[(usize, usize, usize, usize, f32)]) -> Vec<f32> {
        let mut m = vec![0.0f32; mw * mh];
        for &(x0, y0, w, h, v) in rects {
            for y in y0..y0 + h {
                for x in x0..x0 + w {
                    m[y * mw + x] = v;
                }
            }
        }
        m
    }

    #[test]
    fn sizes_are_multiples_of_32_and_bounded() {
        for (w, h) in [
            (1, 1),
            (7, 900),
            (1000, 1000),
            (3840, 2160),
            (1, 30000),
            (40000, 3),
        ] {
            let (dw, dh) = det_size(w, h);
            assert_eq!(dw % 32, 0);
            assert_eq!(dh % 32, 0);
            assert!(dw.max(dh) as f32 <= MAX_SIDE, "{w}x{h} -> {dw}x{dh}");
            assert!(dw >= 32 && dh >= 32);
        }
    }

    #[test]
    fn small_pictures_are_scaled_up_at_most_twice() {
        // 200 x 100 is scaled by the cap of 2 (MIN_SIDE / 200 = 4.8 is cut to 2), then
        // rounded: 400 / 32 = 12.5 rounds to 13 and 200 / 32 = 6.25 rounds to 6.
        assert_eq!(det_size(200, 100), (416, 192));
        // Between MIN_SIDE and MAX_SIDE the picture is not scaled: 1000 / 32 rounds to 31.
        assert_eq!(det_size(1000, 500), (992, 512));
    }

    #[test]
    fn one_block_gives_one_box_inside_the_picture() {
        let m = map_with(64, 64, &[(10, 20, 30, 8, 0.9)]);
        let boxes = boxes_from_map(&m, 64, 64, &PARAMS, 64, 64);
        assert_eq!(boxes.len(), 1);
        let (x0, y0, x1, y1) = bounds(&boxes[0]);
        assert!(x0 <= 10.0 && x1 >= 39.0, "{x0} {x1}");
        assert!(y0 <= 20.0 && y1 >= 27.0, "{y0} {y1}");
        assert!(x0 >= 0.0 && y0 >= 0.0 && x1 <= 63.0 && y1 <= 63.0);
    }

    #[test]
    fn weak_components_are_dropped_by_their_mean_score() {
        // Passes the threshold but its mean (0.3) is under box_thresh 0.45.
        let m = map_with(64, 64, &[(4, 4, 20, 5, 0.3)]);
        assert!(boxes_from_map(&m, 64, 64, &PARAMS, 64, 64).is_empty());
    }

    #[test]
    fn a_single_pixel_is_dropped() {
        let m = map_with(64, 64, &[(30, 30, 1, 1, 0.99)]);
        assert!(boxes_from_map(&m, 64, 64, &PARAMS, 64, 64).is_empty());
    }

    #[test]
    fn diagonal_neighbours_form_one_component() {
        // Two pixels thick, so the box is not a zero-width line.
        let mut m = vec![0.0f32; 64 * 64];
        for k in 0..10 {
            m[(10 + k) * 64 + 10 + k] = 0.9;
            m[(10 + k) * 64 + 11 + k] = 0.9;
        }
        let boxes = boxes_from_map(&m, 64, 64, &PARAMS, 64, 64);
        assert_eq!(boxes.len(), 1);
    }

    #[test]
    fn boxes_are_scaled_back_to_the_picture() {
        // A 128 x 64 picture seen as a 64 x 32 map: everything doubles.
        let m = map_with(64, 32, &[(10, 5, 20, 6, 0.9)]);
        let boxes = boxes_from_map(&m, 64, 32, &PARAMS, 128, 64);
        assert_eq!(boxes.len(), 1);
        let (x0, _, x1, _) = bounds(&boxes[0]);
        assert!(x0 <= 20.0 && x1 >= 58.0, "{x0} {x1}");
    }

    #[test]
    fn thousands_of_components_are_capped_and_fast() {
        // A 1920 x 1920 map with a 3 x 3 block every 8 pixels: about 57,600 components,
        // more than the candidate limit, and every one a valid box.
        let (mw, mh) = (1920usize, 1920usize);
        let mut m = vec![0.0f32; mw * mh];
        for y in (0..mh - 3).step_by(8) {
            for x in (0..mw - 3).step_by(8) {
                for dy in 0..3 {
                    for dx in 0..3 {
                        m[(y + dy) * mw + x + dx] = 0.9;
                    }
                }
            }
        }
        let started = std::time::Instant::now();
        let boxes = boxes_from_map(&m, mw, mh, &PARAMS, 1920, 1920);
        assert!(boxes.len() <= MAX_BOXES);
        assert!(started.elapsed().as_secs() < 20);
    }

    #[test]
    fn candidate_limit_stops_early() {
        let m = map_with(
            200,
            200,
            &[(0, 0, 3, 3, 0.9), (10, 10, 3, 3, 0.9), (20, 20, 3, 3, 0.9)],
        );
        let params = DetParams {
            max_candidates: 1,
            ..PARAMS
        };
        assert!(boxes_from_map(&m, 200, 200, &params, 200, 200).len() <= 1);
    }

    #[test]
    fn huge_and_one_pixel_pictures_give_valid_sizes() {
        let m = vec![0.0f32; 32 * 32];
        assert!(boxes_from_map(&m, 32, 32, &PARAMS, 1, 1).is_empty());
        // A block of map pixels over a 1 x 1 picture: the box shrinks to nothing and is dropped.
        let m = map_with(32, 32, &[(5, 5, 2, 2, 1.0)]);
        assert!(boxes_from_map(&m, 32, 32, &PARAMS, 1, 1).is_empty());
    }
}
