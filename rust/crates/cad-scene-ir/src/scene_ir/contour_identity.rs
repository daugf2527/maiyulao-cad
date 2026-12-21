//! A signature selects candidates; only a verified boundary can replace another.
use super::{
    arc_overlap, canonical_contour_signature, same_ring_bounds, ContourNode, PolyCurveSeg,
};
use crate::transform::ProjectedArc;
use geo::Relate;
use nalgebra::{Matrix2, Vector2};

pub(super) fn support(
    arc: Option<ProjectedArc>,
    segments: Option<&[PolyCurveSeg]>,
) -> Option<ProjectedArc> {
    arc.filter(ProjectedArc::full)
        .or_else(|| arc_overlap::full_conic(segments?))
}

impl ContourNode {
    // A certificate, not a replacement for the original edges or error ledger.
    pub(super) fn support(&self) -> Option<ProjectedArc> {
        support(self.arc, self.curve_segments.as_deref())
    }

    pub(super) fn candidate_key(&self, eps: f64) -> (u128, usize) {
        if self.support().is_some() {
            // A different parameter origin may move every sampled vertex.
            let [x, y, xx, yy] = self.bbox;
            let (hash, _) = canonical_contour_signature(&[[x, y], [xx, yy]], eps);
            (hash, usize::MAX)
        } else {
            canonical_contour_signature(&self.pts, eps)
        }
    }

    pub(super) fn same_boundary(&self, other: &Self) -> bool {
        match (self.support(), other.support()) {
            (Some(a), Some(b)) => {
                let scale = a.u.0.hypot(a.u.1).max(a.v.0.hypot(a.v.1));
                return scale > 0. && arc_overlap::same_conic(a, b, scale);
            }
            (None, None) => {}
            _ => return false,
        }
        if !same_ring_bounds(self.bbox, other.bbox) {
            return false;
        }
        match (&self.curve_segments, &other.curve_segments) {
            (Some(a), Some(b)) => return same_walk(a, b),
            (None, None) => {}
            _ => return false,
        }
        if self.pts == other.pts && self.area == other.area {
            return true;
        }
        if self.is_curved || other.is_curved {
            return false;
        }
        // Retain the original coordinates. Relate accepts reversed, cyclically
        // shifted and collinearly subdivided rings without a drafting epsilon.
        let polygon = |node: &Self| {
            geo::Polygon::new(geo::LineString::from_iter(node.pts.iter().copied()), vec![])
        };
        polygon(self).relate(&polygon(other)).is_equal_topo()
    }
}

fn same_walk(a: &[PolyCurveSeg], b: &[PolyCurveSeg]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    // An edge of a simple closed boundary occurs once. Align it with the
    // same directed interval, not just the same pair of endpoints.
    [false, true].into_iter().any(|reverse| {
        let Some(start) = b.iter().position(|&edge| same_edge(a[0], edge, reverse)) else {
            return false;
        };
        a.iter().enumerate().all(|(i, &edge)| {
            let offset = if reverse { b.len() - i } else { i };
            same_edge(edge, b[(start + offset) % b.len()], reverse)
        })
    })
}

fn same_edge(a: PolyCurveSeg, b: PolyCurveSeg, reverse: bool) -> bool {
    use PolyCurveSeg::{Arc, Line, Shallow};
    let orient = |[p, q]: [[f64; 2]; 2]| if reverse { [q, p] } else { [p, q] };
    let (a, b) = match (a, b) {
        (Line(p, q), Line(r, s)) => return [p, q] == orient([r, s]),
        (Shallow(a, p), Shallow(b, q)) if p == orient(q) => (a, b),
        (Arc(a), Arc(b)) => (a, b),
        _ => return false,
    };
    let Some((_, scale)) = a.crossing_frame() else {
        return false;
    };
    let signed = |x: ProjectedArc| x.det().signum() * x.sweep;
    let direction = if reverse { -1. } else { 1. };
    let tolerance = 128. * f64::EPSILON;
    if (signed(a) - direction * signed(b)).abs() > tolerance * a.sweep.abs()
        || !arc_overlap::same_conic(a, b, scale)
    {
        return false;
    }
    let p = a.point(a.start + a.sweep / 2.);
    let q = b.point(b.start + b.sweep / 2.);
    (p.0 - q.0).hypot(p.1 - q.1) <= tolerance * scale
}

fn axes(arc: ProjectedArc) -> Matrix2<f64> {
    Matrix2::new(arc.u.0, arc.v.0, arc.u.1, arc.v.1)
}

pub(super) fn contains_point(arc: ProjectedArc, [x, y]: [f64; 2]) -> bool {
    axes(arc).try_inverse().is_some_and(|inv| {
        let p = inv * Vector2::new(x - arc.center.0, y - arc.center.1);
        p.norm_squared() <= 1. + 64. * f64::EPSILON
    })
}

fn local_disk_guard(basis: &Matrix2<f64>, inv: &Matrix2<f64>) -> f64 {
    32. * f64::EPSILON * basis.norm() * inv.norm()
}

fn world_tangency_guard(
    arc: ProjectedArc,
    basis: &Matrix2<f64>,
    inv: &Matrix2<f64>,
    origin_mag: f64,
    local_guard: f64,
) -> f64 {
    let coord_mag = origin_mag + arc.center.0.hypot(arc.center.1) + basis.norm();
    let g = 8192. * f64::EPSILON * coord_mag * inv.norm();
    if g.is_finite() && g < 0.05 {
        g.max(local_guard)
    } else {
        local_guard
    }
}

pub(super) fn contains_polygon(
    arc: ProjectedArc,
    points: &[[f64; 2]],
    inner_area: f64,
    outer_area: f64,
    origin_mag: f64,
) -> Option<bool> {
    // The inverse affine image is a convex disk: if both endpoints of every
    // straight edge lie in the closed unit disk, the entire chord lies inside
    // the closed unit disk, even when vertices touch the boundary (`radius == 1`).
    let basis = axes(arc);
    let inv = basis.try_inverse()?;
    let local_guard = local_disk_guard(&basis, &inv);
    if !local_guard.is_finite() || local_guard >= 0.5 {
        return None;
    }
    let tangency_guard = world_tangency_guard(arc, &basis, &inv, origin_mag, local_guard);
    let distinct_area = outer_area - inner_area > 8. * tangency_guard * outer_area;
    let outer_guard = if distinct_area { tangency_guard } else { local_guard };
    let mut max_radius = 0.0_f64;
    for &[x, y] in points {
        let radius = (inv * Vector2::new(x - arc.center.0, y - arc.center.1)).norm();
        if !radius.is_finite() {
            return None;
        }
        if radius > 1. + outer_guard {
            return Some(false);
        }
        max_radius = max_radius.max(radius);
    }
    if max_radius < 1. - local_guard || distinct_area {
        Some(true)
    } else {
        None
    }
}

/// Exact maximum norm `max_{||u||=1} ||delta + map * u||` in the outer unit disk.
fn max_ellipse_norm_in_unit_disk(delta: Vector2<f64>, map: Matrix2<f64>) -> Option<f64> {
    let svd = map.svd(true, false);
    let u_mat = svd.u?;
    let local_delta = u_mat.transpose() * delta;
    let mut s1 = svd.singular_values[0].abs();
    let mut s2 = svd.singular_values[1].abs();
    let mut d1 = local_delta.x.abs();
    let mut d2 = local_delta.y.abs();
    if ![s1, s2, d1, d2].into_iter().all(f64::is_finite) {
        return None;
    }
    if s1 < s2 {
        std::mem::swap(&mut s1, &mut s2);
        std::mem::swap(&mut d1, &mut d2);
    }
    // By reflection symmetry into the first quadrant `[0, pi/2]`, both `(d1 + s1 cos phi)^2`
    // and `(d2 + s2 sin phi)^2` are maximized on `phi in [0, pi/2]`, where
    // `h(phi) = s2*d2/sin(phi) - s1*d1/cos(phi) - (s1^2 - s2^2)` is strictly decreasing.
    let mut max_r = (d1 + s1).hypot(d2).max(d1.hypot(d2 + s2));
    let diff_sq = (s1 - s2) * (s1 + s2);
    if s2 * d2 == 0.0 {
        return Some(max_r);
    }
    if s1 * d1 == 0.0 {
        if diff_sq > s2 * d2 {
            let sin_phi = (s2 * d2) / diff_sq;
            let cos_phi = (1.0 - sin_phi * sin_phi).max(0.0).sqrt();
            max_r = max_r.max((s1 * cos_phi).hypot(d2 + s2 * sin_phi));
        }
        return Some(max_r);
    }
    let (mut lo, mut hi) = (0.0_f64, std::f64::consts::FRAC_PI_2);
    for _ in 0..64 {
        let mid = 0.5 * (lo + hi);
        let (s, c) = mid.sin_cos();
        let g = s2 * d2 * c - s1 * d1 * s - diff_sq * s * c;
        if g > 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let (s, c) = (0.5 * (lo + hi)).sin_cos();
    Some(max_r.max((d1 + s1 * c).hypot(d2 + s2 * s)))
}

/// Work in the outer unit disk. Neither the area ratio nor a vertex of an
/// inscribed polygon is evidence of containment on the supporting curves.
pub(super) fn inside_conic(
    inner: ProjectedArc,
    outer: ProjectedArc,
    inner_area: f64,
    outer_area: f64,
    origin_mag: f64,
) -> Option<bool> {
    let basis = axes(outer);
    let inv = basis.try_inverse()?;
    let delta = inv
        * Vector2::new(
            inner.center.0 - outer.center.0,
            inner.center.1 - outer.center.1,
        );
    let map = inv * axes(inner);
    let local_guard = local_disk_guard(&basis, &inv);
    if !local_guard.is_finite()
        || local_guard >= 0.5
        || !map.iter().chain(delta.iter()).all(|x| x.is_finite())
    {
        return None;
    }
    let tangency_guard = world_tangency_guard(outer, &basis, &inv, origin_mag, local_guard);
    let distinct_area = outer_area - inner_area > 8. * tangency_guard * outer_area;
    let outer_guard = if distinct_area { tangency_guard } else { local_guard };
    let radii = map.singular_values();
    let d = delta.norm();
    if d + radii.max() < 1. - local_guard {
        return Some(true);
    }
    if radii.max() > 1. + outer_guard || d + radii.min() > 1. + outer_guard {
        return Some(false);
    }
    let max_radius = max_ellipse_norm_in_unit_disk(delta, map)?;
    if max_radius > 1. + outer_guard {
        return Some(false);
    }
    if max_radius < 1. - local_guard || distinct_area {
        return Some(true);
    }
    None
}
