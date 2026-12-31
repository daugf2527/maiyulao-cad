//! `diff` compares a 3D `POLYLINE` by the points it shows, height included: its plan box says
//! nothing about where they lie inside it.

use super::*;
use cad_kernel::entity_geom::polyline::polyline3d_curve;

/// Whether two points are at most `tol` apart. A coordinate that is the same on both sides, not a
/// number included, adds no distance, so that a file equals itself.
pub(super) fn near<const N: usize>(a: &[f64; N], b: &[f64; N], tol: f64) -> bool {
    let apart = |(x, y): (&f64, &f64)| if x == y || (x.is_nan() && y.is_nan()) { 0.0 } else { x - y };
    a.iter().zip(b).map(apart).fold(0.0, f64::hypot) <= tol
}

/// The visible vertices of a 3D polyline, where `place` puts them.
pub(super) fn space_points(
    p: &acadrust::entities::Polyline3D,
    place: impl Fn(acadrust::Vector3) -> [f64; 3],
) -> Vec<[f64; 3]> {
    polyline3d_curve(p).iter().map(|v| place(v.position)).collect()
}

/// What `diff` compares of a 3D polyline, and its signature.
pub(super) fn diff_space_polyline(
    p: &acadrust::entities::Polyline3D,
    place: impl Fn(acadrust::Vector3) -> [f64; 3],
    q: &impl Fn(f64) -> i64,
) -> (DiffGeom, String) {
    let pts = space_points(p, place);
    let closed = p.flags.closed;
    let fp = format!("P3:{}:{:016x}", u8::from(closed), space_digest(&pts, closed, q));
    (DiffGeom::SpacePolyline { pts, closed }, fp)
}

/// A digest that does not depend on the direction, or on the start of a closed path.
pub(super) fn space_digest(pts: &[[f64; 3]], closed: bool, q: &impl Fn(f64) -> i64) -> u64 {
    let n = pts.len();
    let forward = |i: usize| pts[i].map(q);
    let reverse = |i: usize| forward(if closed { (n - i) % n } else { n - 1 - i });
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    hash_i64(&mut h, closed.into());
    hash_i64(&mut h, n as i64);
    for point in canonical_traversal(n, closed, forward, reverse) {
        point.into_iter().for_each(|v| hash_i64(&mut h, v));
    }
    h.digest()
}

/// The rule of the 2D polylines: from either end, and from any vertex of a closed path.
pub(super) fn space_within_tol(a: &[[f64; 3]], b: &[[f64; 3]], closed: bool, tol: f64) -> bool {
    let n = a.len();
    if n != b.len() {
        return false;
    }
    if !closed {
        let same = |(p, q): (&[f64; 3], &[f64; 3])| near(p, q, tol);
        return a.iter().zip(b).all(same) || a.iter().zip(b.iter().rev()).all(same);
    }
    n == 0
        || (0..n).filter(|&shift| near(&a[0], &b[shift], tol)).any(|shift| {
            (0..n).all(|i| near(&a[i], &b[(shift + i) % n], tol))
                || (0..n).all(|i| near(&a[i], &b[(shift + n - i) % n], tol))
        })
}
