//! Shapes for text boxes: convex hulls, the smallest rotated rectangle around a set of
//! pixels, and the four corners used to cut a line out of the picture. Plain arithmetic,
//! so the detector's box finding can be tested without a model.

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Point {
    pub x: f32,
    pub y: f32,
}

/// Four corners in order: top left, top right, bottom right, bottom left, as seen in the
/// rectangle's own frame (so the first edge runs along the width).
pub(crate) type Quad = [Point; 4];

/// A rectangle of any rotation: its centre, the unit vector along its width, and its size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rotated {
    pub cx: f32,
    pub cy: f32,
    pub ux: f32,
    pub uy: f32,
    pub w: f32,
    pub h: f32,
}

impl Rotated {
    pub fn corners(&self) -> Quad {
        let (vx, vy) = (-self.uy, self.ux);
        let (hw, hh) = (self.w / 2.0, self.h / 2.0);
        let at = |a: f32, b: f32| Point {
            x: self.cx + self.ux * a + vx * b,
            y: self.cy + self.uy * a + vy * b,
        };
        [at(-hw, -hh), at(hw, -hh), at(hw, hh), at(-hw, hh)]
    }

    /// Grows the rectangle by the distance the DB method asks for: area times ratio over
    /// perimeter, on every side. The centre stays put.
    pub fn unclip(self, ratio: f32) -> Self {
        let perimeter = 2.0 * (self.w + self.h);
        if perimeter <= 0.0 {
            return self;
        }
        let d = self.w * self.h * ratio / perimeter;
        Self {
            w: self.w + 2.0 * d,
            h: self.h + 2.0 * d,
            ..self
        }
    }
}

/// Convex hull by the monotone chain method, counter-clockwise, without repeated points.
/// Sorts `points` in place. Fewer than three distinct points give what there is.
pub(crate) fn convex_hull(points: &mut Vec<Point>) -> Vec<Point> {
    points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    points.dedup();
    if points.len() < 3 {
        return points.to_vec();
    }
    let cross =
        |o: Point, a: Point, b: Point| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut hull: Vec<Point> = Vec::with_capacity(points.len());
    for &p in points.iter() {
        while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    let lower_len = hull.len() + 1;
    for &p in points.iter().rev().skip(1) {
        while hull.len() >= lower_len && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0
        {
            hull.pop();
        }
        hull.push(p);
    }
    hull.pop();
    hull
}

/// The smallest-area rotated rectangle around `points`. It is found by trying each edge of
/// the convex hull as the rectangle's base, which is exact for convex shapes.
/// Returns `None` for an empty input. The sizes are the distances between the outermost
/// points, so one pixel gives a size of 0.
pub(crate) fn min_area_rect(points: &[Point]) -> Option<Rotated> {
    let mut work = points.to_vec();
    let hull = convex_hull(&mut work);
    if hull.is_empty() {
        return None;
    }
    if hull.len() == 1 {
        let p = hull[0];
        return Some(Rotated {
            cx: p.x,
            cy: p.y,
            ux: 1.0,
            uy: 0.0,
            w: 0.0,
            h: 0.0,
        });
    }
    let mut best: Option<(f32, Rotated)> = None;
    let n = hull.len();
    for i in 0..n {
        let a = hull[i];
        let b = hull[(i + 1) % n];
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let len = (dx * dx + dy * dy).sqrt();
        if len == 0.0 {
            continue;
        }
        let (ux, uy) = (dx / len, dy / len);
        let (vx, vy) = (-uy, ux);
        let (mut min_u, mut max_u, mut min_v, mut max_v) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
        for p in &hull {
            let pu = p.x * ux + p.y * uy;
            let pv = p.x * vx + p.y * vy;
            min_u = min_u.min(pu);
            max_u = max_u.max(pu);
            min_v = min_v.min(pv);
            max_v = max_v.max(pv);
        }
        let (w, h) = (max_u - min_u, max_v - min_v);
        let area = w * h;
        if best.is_none_or(|(best_area, _)| area < best_area) {
            let (cu, cv) = ((min_u + max_u) / 2.0, (min_v + max_v) / 2.0);
            let rect = Rotated {
                cx: cu * ux + cv * vx,
                cy: cu * uy + cv * vy,
                ux,
                uy,
                w,
                h,
            };
            best = Some((area, rect));
        }
    }
    best.map(|(_, rect)| rect).or(Some(Rotated {
        cx: hull[0].x,
        cy: hull[0].y,
        ux: 1.0,
        uy: 0.0,
        w: 0.0,
        h: 0.0,
    }))
}

/// Distance between two points.
pub(crate) fn dist(a: Point, b: Point) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

/// The smallest and largest x and y of the corners: the box that holds the quad.
pub(crate) fn bounds(quad: &Quad) -> (f32, f32, f32, f32) {
    let mut out = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in quad {
        out.0 = out.0.min(p.x);
        out.1 = out.1.min(p.y);
        out.2 = out.2.max(p.x);
        out.3 = out.3.max(p.y);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn hull_drops_interior_and_repeated_points() {
        let mut pts = vec![
            p(0.0, 0.0),
            p(4.0, 0.0),
            p(4.0, 4.0),
            p(0.0, 4.0),
            p(2.0, 2.0),
            p(0.0, 0.0),
        ];
        let hull = convex_hull(&mut pts);
        assert_eq!(hull.len(), 4);
        assert!(!hull.contains(&p(2.0, 2.0)));
    }

    #[test]
    fn hull_of_one_or_two_points_is_those_points() {
        assert_eq!(convex_hull(&mut vec![p(1.0, 1.0)]).len(), 1);
        assert_eq!(convex_hull(&mut vec![p(1.0, 1.0), p(1.0, 1.0)]).len(), 1);
        assert_eq!(convex_hull(&mut vec![p(0.0, 0.0), p(3.0, 0.0)]).len(), 2);
    }

    #[test]
    fn axis_aligned_block_gives_its_own_size() {
        let mut pts = Vec::new();
        for x in 10..20 {
            for y in 5..8 {
                pts.push(p(x as f32, y as f32));
            }
        }
        let r = min_area_rect(&pts).unwrap();
        assert!(close(r.w * r.h, 9.0 * 2.0), "{r:?}");
        assert!(close(r.cx, 14.5) && close(r.cy, 6.0), "{r:?}");
    }

    #[test]
    fn rotated_block_is_found_at_its_angle() {
        // A 20 x 4 strip turned by 30 degrees.
        let (c, s) = (30f32.to_radians().cos(), 30f32.to_radians().sin());
        let mut pts = Vec::new();
        for i in 0..=20 {
            for j in 0..=4 {
                let (a, b) = (i as f32 - 10.0, j as f32 - 2.0);
                pts.push(p(50.0 + a * c - b * s, 50.0 + a * s + b * c));
            }
        }
        let r = min_area_rect(&pts).unwrap();
        assert!(close(r.w * r.h, 20.0 * 4.0), "{r:?}");
        // The width runs along the strip, so the axis is 30 degrees (or 120 degrees).
        let angle = r.uy.atan2(r.ux).to_degrees().rem_euclid(180.0);
        assert!((angle - 30.0).abs() < 1.0, "angle {angle}");
    }

    #[test]
    fn single_pixel_has_zero_size() {
        let r = min_area_rect(&[p(3.0, 4.0)]).unwrap();
        assert_eq!((r.w, r.h), (0.0, 0.0));
        assert!(min_area_rect(&[]).is_none());
    }

    #[test]
    fn unclip_grows_each_side_by_area_over_perimeter() {
        let r = Rotated {
            cx: 0.0,
            cy: 0.0,
            ux: 1.0,
            uy: 0.0,
            w: 10.0,
            h: 2.0,
        };
        let g = r.unclip(1.5);
        // d = 20 * 1.5 / 24 = 1.25
        assert!(close(g.w, 12.5) && close(g.h, 4.5), "{g:?}");
        let zero = Rotated {
            w: 0.0,
            h: 0.0,
            ..r
        };
        assert_eq!(zero.unclip(1.5), zero);
    }

    #[test]
    fn corners_run_along_width_then_height() {
        let r = Rotated {
            cx: 10.0,
            cy: 10.0,
            ux: 0.0,
            uy: 1.0,
            w: 4.0,
            h: 2.0,
        };
        let q = r.corners();
        assert!(close(dist(q[0], q[1]), 4.0), "width edge {q:?}");
        assert!(close(dist(q[0], q[3]), 2.0), "height edge {q:?}");
        let (x0, y0, x1, y1) = bounds(&q);
        assert!(close(x0, 9.0) && close(x1, 11.0) && close(y0, 8.0) && close(y1, 12.0));
    }
}
