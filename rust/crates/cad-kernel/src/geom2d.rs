//! Pure 2D geometric primitives, bounding-box algebra, polygon area/perimeter,
//! adaptive exact `orient2d`, and boundary-inclusive point-in-polygon tests.
//!
//! Zero external geometry-crate dependencies: all routines operate on plain `[f64; 2]` /
//! `[f64; 4]` coordinates and scale-adaptive tolerances from [`crate::ScaleContext`].

/// Maximum finite coordinate magnitude accepted as safe CAD geometry (`1e15`).
pub const MAX_SAFE_COORD: f64 = 1e15;

/// True iff `v` is finite and within `[-MAX_SAFE_COORD, MAX_SAFE_COORD]`.
#[inline]
pub fn coord_is_valid(v: f64) -> bool {
    v.is_finite() && v.abs() <= MAX_SAFE_COORD
}

/// True iff every component of the 3D point `(x, y, z)` passes [`coord_is_valid`].
///
/// The single rule behind the loader probe (`invalid_coordinates`) and every geometry
/// extractor: a stored Z is part of the entity even where plan view never reads it, so a
/// NaN/Inf/out-of-range Z marks the entity as undefined instead of being silently dropped by
/// an XY projection.
#[inline]
pub fn xyz_is_valid(x: f64, y: f64, z: f64) -> bool {
    coord_is_valid(x) && coord_is_valid(y) && coord_is_valid(z)
}

/// Normalize an axis-aligned 2D bounding box `[x0, y0, x1, y1]` so `xmin <= xmax` and `ymin <= ymax`.
#[inline]
pub fn normalize_bbox(b: [f64; 4]) -> [f64; 4] {
    [
        b[0].min(b[2]),
        b[1].min(b[3]),
        b[0].max(b[2]),
        b[1].max(b[3]),
    ]
}

/// Closed-interval intersection predicate for two normalized 2D bounding boxes.
#[inline]
pub fn boxes_intersect(a: [f64; 4], b: [f64; 4]) -> bool {
    !(a[2] < b[0] || a[0] > b[2] || a[3] < b[1] || a[1] > b[3])
}

/// Union of two normalized 2D bounding boxes.
#[inline]
pub fn union_box(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// Compute the axis-aligned bounding box of a non-empty point slice, returning `None` if
/// empty or if any coordinate fails [`coord_is_valid`].
pub fn bbox_from_points(pts: &[[f64; 2]]) -> Option<[f64; 4]> {
    if pts.is_empty() {
        return None;
    }
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for &[x, y] in pts {
        if !coord_is_valid(x) || !coord_is_valid(y) {
            return None;
        }
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x);
        b[3] = b[3].max(y);
    }
    Some(b)
}

/// Euclidean perimeter (or open path length when `closed == false`) of a 2D polyline.
pub fn polyline_perimeter(pts: &[[f64; 2]], closed: bool) -> f64 {
    if pts.len() < 2 {
        return 0.0;
    }
    let next = pts.iter().skip(1).chain(closed.then_some(&pts[0]));
    pts.iter()
        .zip(next)
        .map(|(&a, &b)| (b[0] - a[0]).hypot(b[1] - a[1]))
        .sum()
}

/// Signed shoelace area of a 2D polygon contour (positive for counterclockwise winding).
/// Shifts coordinates relative to the first vertex to preserve precision at large world offsets.
#[inline]
pub fn contour_signed_area(pts: &[[f64; 2]]) -> f64 {
    signed_walk_area(pts.iter().copied())
}

/// Net area of a resolved polygon (first ring is the shell, others are holes).
/// Winding is immaterial. Multiple independent shells must be measured separately.
pub fn shape_net_area(shape: &[Vec<[f64; 2]>]) -> f64 {
    let Some((outer, holes)) = shape.split_first() else { return 0.0 };
    holes.iter()
        .fold(contour_signed_area(outer).abs(), |net, hole| net - contour_signed_area(hole).abs())
        .max(0.0)
}

/// Signed shoelace area over any iterator of 2D vertices, anchored at the first vertex for
/// numerical stability on large world coordinates.
pub fn signed_walk_area(mut vertices: impl Iterator<Item = [f64; 2]>) -> f64 {
    let Some([ox, oy]) = vertices.next() else {
        return 0.0;
    };
    if !ox.is_finite() || !oy.is_finite() {
        return 0.0;
    }
    let Some([x, y]) = vertices.next() else {
        return 0.0;
    };
    let (mut ax, mut ay) = (x - ox, y - oy);
    let mut sum = 0.0;
    for [x, y] in vertices {
        let (bx, by) = (x - ox, y - oy);
        sum += ax * by - bx * ay;
        (ax, ay) = (bx, by);
    }
    0.5 * sum
}

#[inline]
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let bv = x - a;
    let err = (a - (x - bv)) + (b - bv);
    (x, err)
}

#[inline]
fn two_diff(a: f64, b: f64) -> (f64, f64) {
    let x = a - b;
    let bv = a - x;
    let err = (a - (x + bv)) + (bv - b);
    (x, err)
}

#[inline]
fn two_prod(a: f64, b: f64) -> (f64, f64) {
    let p = a * b;
    let err = a.mul_add(b, -p);
    (p, err)
}

#[inline]
fn grow_expansion_in_place(buf: &mut [f64; 24], len: &mut usize, b: f64) {
    let mut q = b;
    let mut out_idx = 0usize;
    let n = *len;
    for i in 0..n {
        let (sum, err) = two_sum(q, buf[i]);
        q = sum;
        if err != 0.0 {
            buf[out_idx] = err;
            out_idx += 1;
        }
    }
    if q != 0.0 && out_idx < buf.len() {
        buf[out_idx] = q;
        out_idx += 1;
    }
    *len = out_idx;
}

#[inline]
fn add_two_prod(buf: &mut [f64; 24], len: &mut usize, x: f64, y: f64) {
    if x == 0.0 || y == 0.0 {
        return;
    }
    let (hi, lo) = two_prod(x, y);
    if lo != 0.0 {
        grow_expansion_in_place(buf, len, lo);
    }
    if hi != 0.0 {
        grow_expansion_in_place(buf, len, hi);
    }
}

fn orient2d_exact(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    let (acx_hi, acx_lo) = two_diff(a[0], c[0]);
    let (bcx_hi, bcx_lo) = two_diff(b[0], c[0]);
    let (acy_hi, acy_lo) = two_diff(a[1], c[1]);
    let (bcy_hi, bcy_lo) = two_diff(b[1], c[1]);

    let mut buf = [0.0_f64; 24];
    let mut len = 0usize;

    // +(a.x - c.x) * (b.y - c.y)
    add_two_prod(&mut buf, &mut len, acx_hi, bcy_hi);
    add_two_prod(&mut buf, &mut len, acx_hi, bcy_lo);
    add_two_prod(&mut buf, &mut len, acx_lo, bcy_hi);
    add_two_prod(&mut buf, &mut len, acx_lo, bcy_lo);

    // -(a.y - c.y) * (b.x - c.x)
    add_two_prod(&mut buf, &mut len, -acy_hi, bcx_hi);
    add_two_prod(&mut buf, &mut len, -acy_hi, bcx_lo);
    add_two_prod(&mut buf, &mut len, -acy_lo, bcx_hi);
    add_two_prod(&mut buf, &mut len, -acy_lo, bcx_lo);

    if len == 0 {
        return 0.0;
    }
    let sum: f64 = buf[..len].iter().copied().sum();
    if sum != 0.0 {
        sum
    } else {
        buf[len - 1]
    }
}

/// Adaptive exact 2D orientation predicate `(a.x - c.x)*(b.y - c.y) - (a.y - c.y)*(b.x - c.x)`.
///
/// Positive for a counterclockwise turn `a -> b -> c`, negative for clockwise, zero if collinear.
#[inline]
pub fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    let det_left = (a[0] - c[0]) * (b[1] - c[1]);
    let det_right = (a[1] - c[1]) * (b[0] - c[0]);
    let det = det_left - det_right;
    if !det.is_finite() {
        return det;
    }
    let det_sum = if det_left > 0.0 {
        if det_right <= 0.0 {
            return det;
        }
        det_left + det_right
    } else if det_left < 0.0 {
        if det_right >= 0.0 {
            return det;
        }
        -det_left - det_right
    } else {
        return det;
    };
    // Shewchuk's ccwerrboundA = (3 + 16 * eps) * eps for binary64 (eps = 2^-53).
    const CCW_ERR_BOUND_A: f64 = 3.3306690738754716e-16;
    if det.abs() >= CCW_ERR_BOUND_A * det_sum {
        return det;
    }
    orient2d_exact(a, b, c)
}

/// Ray-crossing & boundary-contact predicate for a single polygon edge `a -> b` against query `p`.
///
/// Returns `None` on boundary contact within `eps`. Otherwise returns `Some(crosses)` for a
/// horizontal ray to the right (`left == false`) or to the left (`left == true`), using exact
/// orientation rather than rounded X intercepts.
#[inline]
pub fn ring_edge_crosses(
    p: [f64; 2],
    a: [f64; 2],
    b: [f64; 2],
    eps: f64,
    left: bool,
) -> Option<bool> {
    if p[1] < a[1].min(b[1]) - eps || p[1] > a[1].max(b[1]) + eps {
        return Some(false);
    }
    let straddles = (a[1] > p[1]) != (b[1] > p[1]);
    if p[0] < a[0].min(b[0]) - eps {
        return Some(straddles && !left);
    }
    if p[0] > a[0].max(b[0]) + eps {
        return Some(straddles && left);
    }
    let turn = orient2d(a, b, p);
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let eps2 = eps * eps;
    if turn * turn <= eps2 * (dx * dx + dy * dy) {
        // Test the nearer end in its own coordinates, even for tiny edges.
        let (ax, ay) = (p[0] - a[0], p[1] - a[1]);
        let (bx, by) = (p[0] - b[0], p[1] - b[1]);
        let on_edge = if a == b || ax * dx + ay * dy < 0.0 {
            ax * ax + ay * ay <= eps2
        } else if bx * dx + by * dy > 0.0 {
            bx * bx + by * by <= eps2
        } else {
            true
        };
        if on_edge {
            return None;
        }
    }
    Some(straddles && ((turn > 0.0) == (dy > 0.0)) != left)
}

/// True iff point `p` lies strictly inside `poly` OR within `eps` of its boundary (single pass).
pub fn point_in_or_on_polygon(p: [f64; 2], poly: &[[f64; 2]], eps: f64) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut a = poly[n - 1];
    for &b in poly {
        let Some(crosses) = ring_edge_crosses(p, a, b, eps, false) else {
            return true;
        };
        inside ^= crosses;
        a = b;
    }
    inside
}

/// Round a floating-point output metric to 12 significant digits (scale-invariant,
/// preserving micro/meter-scale precision instead of fixed-decimal truncation).
#[inline]
pub fn round_sig12(v: f64) -> f64 {
    crate::ScaleContext::round_sig12(v)
}

/// Boundary-inclusive point-in-polygon query using a scale-relative tolerance derived from
/// `poly`'s extent (`ScaleContext::polygon_boundary_eps`).
pub fn point_in_polygon(px: f64, py: f64, poly: &[[f64; 2]]) -> bool {
    let eps = crate::ScaleContext::polygon_boundary_eps(poly);
    point_in_or_on_polygon([px, py], poly, eps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coord_validity_and_bbox_ops() {
        assert!(coord_is_valid(0.0));
        assert!(coord_is_valid(MAX_SAFE_COORD));
        assert!(coord_is_valid(-MAX_SAFE_COORD));
        assert!(!coord_is_valid(MAX_SAFE_COORD * 1.01));
        assert!(!coord_is_valid(f64::NAN));
        assert!(!coord_is_valid(f64::INFINITY));

        assert_eq!(normalize_bbox([10.0, 20.0, -5.0, 2.0]), [-5.0, 2.0, 10.0, 20.0]);
        assert!(boxes_intersect([0.0, 0.0, 10.0, 10.0], [10.0, 10.0, 20.0, 20.0]));
        assert!(!boxes_intersect([0.0, 0.0, 10.0, 10.0], [10.1, 0.0, 20.0, 10.0]));
        assert_eq!(
            union_box([0.0, 2.0, 5.0, 6.0], [-1.0, 3.0, 4.0, 9.0]),
            [-1.0, 2.0, 5.0, 9.0]
        );
        assert_eq!(bbox_from_points(&[]), None);
        assert_eq!(bbox_from_points(&[[0.0, 0.0], [f64::NAN, 1.0]]), None);
        assert_eq!(
            bbox_from_points(&[[3.0, -2.0], [-1.0, 5.0], [2.0, 0.0]]),
            Some([-1.0, -2.0, 3.0, 5.0])
        );
    }

    #[test]
    fn shape_net_area_handles_reversed_holes_and_empty_rings() {
        let outer = vec![[0., 0.], [10., 0.], [10., 5.], [0., 5.]];
        let a = vec![[1., 1.], [2., 1.], [2., 3.], [1., 3.]];
        let b = vec![[3., 1.], [3., 2.], [6., 2.], [6., 1.]];
        assert_eq!(shape_net_area(&[]), 0.);
        assert_eq!(shape_net_area(&[outer, a, vec![], b]), 45.);
    }

    #[test]
    fn perimeter_and_signed_area_shift_invariant() {
        let rect = [[0.0, 0.0], [10.0, 0.0], [10.0, 4.0], [0.0, 4.0]];
        assert!((polyline_perimeter(&rect, true) - 28.0).abs() < 1e-12);
        assert!((polyline_perimeter(&rect, false) - 24.0).abs() < 1e-12);
        assert!((contour_signed_area(&rect) - 40.0).abs() < 1e-12);

        let shifted: Vec<[f64; 2]> = rect.iter().map(|&[x, y]| [x + 1e9, y - 1e9]).collect();
        assert!((contour_signed_area(&shifted) - 40.0).abs() < 1e-9);

        let rev: Vec<[f64; 2]> = rect.iter().rev().copied().collect();
        assert!((contour_signed_area(&rev) - (-40.0)).abs() < 1e-12);
    }

    #[test]
    fn orient2d_and_point_in_polygon_handle_extreme_scales() {
        // Sub-ULP offset lost in naive subtraction: (1 + EPSILON) - 4 rounds to -3.
        let a = [0.0, 0.0];
        let b = [1.0, 1.0 + f64::EPSILON];
        let c = [4.0, 4.0];
        assert!(orient2d(a, b, c) < 0.0);
        assert!(orient2d(a, c, b) > 0.0);
        assert_eq!(orient2d(a, [1.0, 1.0], c), 0.0);
        assert_eq!(orient2d(a, c, [1.0, 2.0]), 4.0);

        // Long edge (2^40) with tiny local offset near origin.
        let far = 2_f64.powi(40);
        let mut pts = vec![[far, far], [0.0, 0.0], [far, 0.0]];
        for _ in 0..2 {
            for (y, expected) in [(1.00001, false), (1.000001, true), (1.0, true), (0.99999, true)] {
                assert_eq!(point_in_polygon(1.0, y, &pts), expected, "{pts:?}, {y}");
            }
            pts.reverse();
        }

        // Micro-scale polygon.
        let tiny = [[0.0, 0.0], [5e-13, 0.0], [5e-13, 5e-13], [0.0, 5e-13]];
        assert!(point_in_or_on_polygon([2e-13, 5e-13], &tiny, 1e-16));
        assert!(!point_in_or_on_polygon([2e-13, 5.01e-13], &tiny, 1e-16));
    }
}
