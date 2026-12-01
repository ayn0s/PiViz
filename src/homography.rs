//! Plane-to-plane perspective transforms (homographies) from four point pairs.

use bevy::math::{DMat3, DVec3, Mat3, Vec2};

/// The homography mapping each `from[i]` to `to[i]`, or `None` for a degenerate quad.
pub fn from_quads(from: [Vec2; 4], to: [Vec2; 4]) -> Option<Mat3> {
    // h33 = 1; each pair gives two linear equations in the 8 other coefficients.
    let mut a = [[0.0f64; 8]; 8];
    let mut b = [0.0f64; 8];
    for (i, (p, q)) in from.iter().zip(&to).enumerate() {
        let (x, y) = (f64::from(p.x), f64::from(p.y));
        let (u, v) = (f64::from(q.x), f64::from(q.y));
        a[2 * i] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y];
        a[2 * i + 1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y];
        b[2 * i] = u;
        b[2 * i + 1] = v;
    }
    let h = solve(a, b)?;
    let m = DMat3::from_cols(
        DVec3::new(h[0], h[3], h[6]),
        DVec3::new(h[1], h[4], h[7]),
        DVec3::new(h[2], h[5], 1.0),
    );
    // A homography is defined up to a factor, sign included: make w positive inside the quad,
    // so "w > 0" means "in front of the camera" for whoever applies it.
    let center = from.iter().fold(Vec2::ZERO, |acc, p| acc + *p) / 4.0;
    let w = (m * center.as_dvec2().extend(1.0)).z;
    let m = if w < 0.0 { -m } else { m };
    // A singular matrix flattens the plane onto a line: not invertible, useless here.
    (m.is_finite() && m.determinant().abs() > 1e-12).then(|| m.as_mat3())
}

/// Applies `h` to `p`; `None` when the point maps behind the projection (w <= 0).
pub fn apply(h: &Mat3, p: Vec2) -> Option<Vec2> {
    let r = *h * p.extend(1.0);
    (r.z > 1e-6).then(|| r.truncate() / r.z)
}

/// Maps the segment `a`-`b`, keeping only its part in front of the projection (w > 0), so lines
/// crossing the horizon are cut there instead of wrapping around.
pub fn clip_segment(h: &Mat3, a: Vec2, b: Vec2) -> Option<(Vec2, Vec2)> {
    let w = |p: Vec2| (*h * p.extend(1.0)).z;
    let (wa, wb) = (w(a), w(b));
    // Keep away from w = 0, where points fly off to infinity.
    let min = wa.max(wb) * 0.02;
    if wa.max(wb) <= 1e-6 {
        return None;
    }
    // w is linear along the segment.
    let cut =
        |from: Vec2, to: Vec2, wf: f32, wt: f32| from + (to - from) * ((min - wf) / (wt - wf));
    let a2 = if wa < min { cut(a, b, wa, wb) } else { a };
    let b2 = if wb < min { cut(b, a, wb, wa) } else { b };
    Some((apply(h, a2)?, apply(h, b2)?))
}

/// Where the lines through `p` along `d` and through `q` along `e` cross; `None` when parallel.
pub fn intersect(p: Vec2, d: Vec2, q: Vec2, e: Vec2) -> Option<Vec2> {
    let cross = d.perp_dot(e);
    if cross.abs() < 1e-6 * d.length() * e.length() {
        return None;
    }
    let p = p + d * ((q - p).perp_dot(e) / cross);
    p.is_finite().then_some(p)
}

/// Where the line through `p` along `d` meets the ray from `q` along `e`; `None` when it misses.
pub fn ray_hit(p: Vec2, d: Vec2, q: Vec2, e: Vec2) -> Option<Vec2> {
    intersect(p, d, q, e).filter(|hit| (*hit - q).dot(e) > 0.0)
}

/// Solves `a·x = b` by Gaussian elimination with partial pivoting; `None` for a singular system.
pub fn solve<const N: usize>(mut a: [[f64; N]; N], mut b: [f64; N]) -> Option<[f64; N]> {
    for col in 0..N {
        let pivot = (col..N).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[pivot][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, pivot);
        b.swap(col, pivot);
        let (top, rest) = a.split_at_mut(col + 1);
        let pivot_row = &top[col];
        for (offset, row) in rest.iter_mut().enumerate() {
            let f = row[col] / pivot_row[col];
            for (x, p) in row.iter_mut().zip(pivot_row).skip(col) {
                *x -= f * p;
            }
            b[col + 1 + offset] -= f * b[col];
        }
    }
    let mut x = [0.0; N];
    for row in (0..N).rev() {
        let sum: f64 = (row + 1..N).map(|k| a[row][k] * x[k]).sum();
        x[row] = (b[row] - sum) / a[row][row];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::math::Vec3;

    const UNIT: [Vec2; 4] = [
        Vec2::new(0.0, 0.0),
        Vec2::new(1.0, 0.0),
        Vec2::new(1.0, 1.0),
        Vec2::new(0.0, 1.0),
    ];

    #[test]
    fn maps_the_corners_and_inverts() {
        let quad = [
            Vec2::new(0.12, 0.55),
            Vec2::new(0.91, 0.58),
            Vec2::new(0.97, 0.83),
            Vec2::new(0.04, 0.79),
        ];
        let forward = from_quads(UNIT, quad).unwrap();
        let back = from_quads(quad, UNIT).unwrap();
        for (p, q) in UNIT.iter().zip(&quad) {
            assert!(apply(&forward, *p).unwrap().distance(*q) < 1e-5);
            assert!(apply(&back, *q).unwrap().distance(*p) < 1e-5);
        }
        // Straight lines stay straight: the middle of an edge lands on the image of that edge.
        let mid = apply(&forward, Vec2::new(0.5, 0.0)).unwrap();
        let (a, b) = (quad[0], quad[1]);
        assert!((b - a).perp_dot(mid - a).abs() < 1e-5);
    }

    #[test]
    fn segments_are_cut_at_the_horizon() {
        // w = 1 - 2y: everything below y = 0.5 is behind the projection.
        let h = Mat3::from_cols(Vec3::X, Vec3::new(0.0, 1.0, -2.0), Vec3::Z);
        let (a, b) = clip_segment(&h, Vec2::new(0.3, 0.0), Vec2::new(0.3, 1.0)).unwrap();
        assert_eq!(a, Vec2::new(0.3, 0.0));
        assert!(b.y.is_finite() && b.y > 0.0);
        assert!(clip_segment(&h, Vec2::new(0.0, 0.8), Vec2::new(1.0, 0.9)).is_none());
    }

    #[test]
    fn rejects_degenerate_quads() {
        let line = [
            Vec2::ZERO,
            Vec2::new(1.0, 0.0),
            Vec2::new(2.0, 0.0),
            Vec2::new(3.0, 0.0),
        ];
        assert!(from_quads(UNIT, line).is_none());
    }
}
