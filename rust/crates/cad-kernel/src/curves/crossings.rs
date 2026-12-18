//! Recheck a local two-curve boundary independently of its sampled chords.
use super::{lerp_parameter, SplineSpan};
use crate::transform::ProjectedArc;
use kurbo::{
    common::{GAUSS_LEGENDRE_COEFFS_16, GAUSS_LEGENDRE_COEFFS_32},
    Affine, CubicBez, ParamCurve, ParamCurveArclen, ParamCurveArea, ParamCurveDeriv, PathSeg,
    Point,
};
use polycool::Poly;
use std::f64::consts::{PI, TAU};

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct ArcCrossing {
    pub local: f64,
    pub parameter: f64,
    pub angle: f64,
    pub point: [f64; 2],
    pub residual: f64,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct ArcLens {
    pub hits: [ArcCrossing; 2],
    pub area: f64,
}

impl ProjectedArc {
    /// The inverse affine map must be stable enough for finite-arc root checks.
    pub fn crossing_frame(&self) -> Option<(f64, f64)> {
        let det = self.det();
        let scale = self.u.0.hypot(self.u.1).max(self.v.0.hypot(self.v.1));
        if !det.is_finite()
            || det.abs() <= scale * scale * f64::EPSILON.sqrt()
            || !self.start.is_finite()
            || !(0.0..TAU).contains(&self.sweep.abs())
            || self.sweep == 0.0
        {
            return None;
        }
        Some((det, scale))
    }
}

fn projected(p: Point, w: Point) -> Point {
    (p.to_vec2() / w.x).to_point()
}

// Both integrals use the start of the piece as their local origin.
// Agreement between orders detects unstable subdivisions, not a global error bound.
fn rational_piece(num: CubicBez, den: CubicBez, a: f64, b: f64) -> Option<(f64, f64)> {
    // An eccentric projection may vary too quickly for a single panel.
    // Bound total work, not just recursion depth, and reject unresolved spans.
    let mut remaining = 15;
    rational_panel(num, den, a, b, &mut remaining)
}

fn rational_panel(
    num: CubicBez,
    den: CubicBez,
    a: f64,
    b: f64,
    remaining: &mut usize,
) -> Option<(f64, f64)> {
    *remaining = remaining.checked_sub(1)?;
    let start = projected(num.eval(a), den.eval(a));
    let end = projected(num.eval(b), den.eval(b));
    let dn = num.deriv();
    let dw = den.deriv();
    let half = (b - a) * 0.5;
    let mid = a.midpoint(b);
    let integrate = |rule: &[(f64, f64)]| {
        let (mut length, mut area) = (0., 0.);
        for &(weight, node) in rule {
            let t = node.mul_add(half, mid);
            let w = den.eval(t).x;
            let p = num.eval(t).to_vec2() / w;
            let d = (dn.eval(t).to_vec2() - p * dw.eval(t).x) / w;
            length += weight * d.hypot();
            area += weight * (p - start.to_vec2()).cross(d);
        }
        (area * half * 0.5, length * half)
    };
    let (area, length) = integrate(GAUSS_LEGENDRE_COEFFS_32);
    let (check_area, check_length) = integrate(GAUSS_LEGENDRE_COEFFS_16);
    let tol =
        1e-10 * length + 128. * f64::EPSILON * start.to_vec2().hypot().max(end.to_vec2().hypot());
    if !length.is_finite() || length <= 0. || !area.is_finite() || !start.is_finite() || !end.is_finite() {
        return None;
    }
    if length + tol >= start.distance(end)
        && (length - check_length).abs() <= tol
        && (area - check_area).abs() <= tol * length
    {
        return Some((area, length));
    }
    if !(a < mid && mid < b) {
        return None;
    }
    let (left, l) = rational_panel(num, den, a, mid, remaining)?;
    let (right, r) = rational_panel(num, den, mid, b, remaining)?;
    // Each child was closed along its own chord. Restore the oriented
    // triangle between those chords and the parent chord exactly once.
    let join = projected(num.eval(mid), den.eval(mid));
    let combined = left + right + (join - start).cross(end - start) * 0.5;
    (combined.is_finite() && (l + r).is_finite()).then_some((combined, l + r))
}

impl SplineSpan {
    /// Two interior transverse crossings bounding a convex lens. In the
    /// affine basis of B(u) = b0 + v*u + w*u^2, A(t) has coordinates
    /// (X(t), Y(t)); its intersections satisfy X(t)^2 - Y(t) = 0.
    pub fn quadratic_lens(&self, other: &Self) -> Option<[([f64; 2], [f64; 2]); 2]> {
        let (PathSeg::Quad(a), PathSeg::Quad(b)) = (self.polynomial()?, other.polynomial()?) else {
            return None;
        };
        let v = (b.p1 - b.p0) * 2.;
        let w = (b.p2 - b.p1) - (b.p1 - b.p0);
        let det = v.cross(w);
        let scale = v.hypot().max(w.hypot());
        let coord = [a.p0, a.p1, a.p2, b.p0, b.p1, b.p2]
            .iter()
            .map(|p| p.x.abs().max(p.y.abs()))
            .fold(scale, f64::max);
        let eps = 128. * f64::EPSILON * coord;
        let error = eps * scale / det.abs();
        if !error.is_finite() || error >= 1e-7 {
            return None;
        }
        let coeff = [
            a.p0 - b.p0,
            (a.p1 - a.p0) * 2.,
            (a.p2 - a.p1) - (a.p1 - a.p0),
        ];
        let [x, y, z] = coeff.map(|p| p.cross(w) / det);
        let [l, m, n] = coeff.map(|p| v.cross(p) / det);
        let poly = Poly::new([
            x * x - l,
            2. * x * y - m,
            y * y + 2. * x * z - n,
            2. * y * z,
            z * z,
        ]);
        let tol = 32. * f64::EPSILON;
        if !poly.is_finite()
            || poly
                .deriv()
                .roots_between(0., 1., tol)
                .iter()
                .any(|&t| poly.eval(t).abs() <= error)
        {
            return None;
        }
        let mut hits = Vec::new();
        for &t in poly.roots_between(0., 1., tol).iter() {
            let u = x + t * (y + t * z);
            if !(0. < t && t < 1. && 0. < u && u < 1.) || poly.deriv().eval(t).abs() <= error.sqrt()
            {
                return None;
            }
            let p = a.eval(t);
            let q = b.eval(u);
            if !p.is_finite() || !q.is_finite() || p.distance(q) > eps {
                return None;
            }
            hits.push(([t, u], [p.x, p.y]));
        }
        let [first, last] = hits.as_slice() else {
            return None;
        };
        let start = a.eval(first.0[0]);
        let chord = a.eval(last.0[0]) - start;
        let side = |p: Point| chord.cross(p - start);
        let sa = side(a.eval((first.0[0] + last.0[0]) / 2.));
        let sb = side(b.eval((first.0[1] + last.0[1]) / 2.));
        (sa * sb < 0. && sa.abs().min(sb.abs()) > eps * chord.hypot()).then_some([*first, *last])
    }

    /// End point, signed area relative to the chord, and length. Integrate
    /// near the start point to keep large drawing offsets out of Green's sum.
    pub fn measure_piece(&self, a: f64, b: f64) -> Option<([f64; 2], f64, f64)> {
        if !(0. <= a && a < b && b <= 1.) {
            return None;
        }
        let Some(seg) = self.polynomial() else {
            let super::SpanGeometry::Weighted(net) = &self.geometry else {
                return None;
            };
            let &[x, y, _] = net.first()?;
            let origin = Point::new(x, y);
            let (num, den) = self.homogeneous(|p| (p - origin).to_point()).ok()?;
            let (area, length) = rational_piece(num, den, a, b)?;
            let end = origin + projected(num.eval(b), den.eval(b)).to_vec2();
            return end.is_finite().then_some(([end.x, end.y], area, length));
        };
        let start = seg.eval(a);
        let end = seg.eval(b);
        let local = Affine::translate(-start.to_vec2()) * seg;
        let part = local.subsegment(a..b);
        let length = part.arclen(start.distance(end).max(f64::MIN_POSITIVE) * 1e-10);
        let area = part.signed_area();
        (length.is_finite() && length > 0. && area.is_finite() && end.is_finite()).then_some((
            [end.x, end.y],
            area,
            length,
        ))
    }

    /// Transverse intersections on the entire span and finite projected arc.
    /// A failed or tangential solve is never an empty result.
    pub fn arc_crossings(&self, arc: &ProjectedArc) -> Result<Vec<ArcCrossing>, &'static str> {
        self.solve_arc(arc).map(|(hits, _, _, _)| hits)
    }

    fn radial_polynomial(
        &self,
        arc: &ProjectedArc,
    ) -> Result<([f64; 7], CubicBez, CubicBez, f64), &'static str> {
        let (det, scale) = arc.crossing_frame().ok_or("degenerate_arc")?;
        // In the (u,v) basis the projected conic is the unit circle.
        let unit = |p: Point| {
            let x = p.x - arc.center.0;
            let y = p.y - arc.center.1;
            Point::new(
                (x * arc.v.1 - y * arc.v.0) / det,
                (y * arc.u.0 - x * arc.u.1) / det,
            )
        };
        let (bez, den) = self.homogeneous(unit)?;
        if [den.p0, den.p1, den.p2, den.p3]
            .iter()
            .any(|p| p.x <= f64::EPSILON.sqrt())
        {
            return Err("ill_conditioned");
        }
        let power = |cubic: CubicBez| {
            let [a, b, c, d] = [cubic.p0, cubic.p1, cubic.p2, cubic.p3];
            [
                a.to_vec2(),
                (b - a) * 3.,
                ((c - b) - (b - a)) * 3.,
                (d - c) - (c - b) * 2. + (b - a),
            ]
        };
        // Solve X^2 + Y^2 - W^2 = 0 in homogeneous coordinates.
        let xy = power(bez);
        let w = power(den);
        let mut coeff = [0.; 7];
        for (i, x) in xy.iter().enumerate() {
            for (j, y) in xy.iter().enumerate() {
                coeff[i + j] += x.dot(*y) - w[i].x * w[j].x;
            }
        }
        let poly = Poly::new(coeff);
        let error = 128.
            * f64::EPSILON
            * (1. + arc.center.0.abs().max(arc.center.1.abs()) / scale)
            * (scale * scale / det.abs());
        if !poly.is_finite() || !error.is_finite() || error >= 1e-6 {
            return Err("ill_conditioned");
        }
        Ok((coeff, bez, den, error))
    }

    /// Parameters at radial extrema, transverse contacts and arc sample rays.
    /// On a short angularly monotone polynomial span these partition the
    /// projected strip into pieces whose sampled chords cannot alternate sides.
    pub fn radial_stations(&self, arc: &ProjectedArc, n: usize) -> Option<Vec<f64>> {
        self.polynomial()?;
        let (coeff, bez, _, error) = self.radial_polynomial(arc).ok()?;
        let points = [bez.p0, bez.p1, bez.p2, bez.p3].map(|p| p.to_vec2());
        let sign = points[0].cross(points[3]).signum();
        // Ordered control rays within a half plane imply a monotone angle.
        for (i, p) in points.iter().enumerate() {
            if (p.hypot() - 1.).abs() > 0.1
                || points[i + 1..]
                    .iter()
                    .any(|q| p.dot(*q) <= 0. || sign * p.cross(*q) < 0.)
            {
                return None;
            }
        }
        let angle = |p: kurbo::Vec2| {
            let a = ((p.atan2() - arc.start) * arc.sweep.signum()).rem_euclid(TAU);
            if TAU - a < error {
                0.
            } else {
                a
            }
        };
        let a = angle(points[0]);
        let b = angle(points[3]);
        if n == 0
            || a.max(b) > arc.sweep.abs() + error
            || (b - a) * arc.sweep.signum() * sign <= 0.
            || (a - b).abs() >= PI / 2.
        {
            return None;
        }
        let poly = Poly::new(coeff);
        let tol = 32. * f64::EPSILON;
        let mut cuts = vec![0., 1.];
        cuts.extend(poly.deriv().roots_between(0., 1., tol).iter().copied());
        cuts.sort_by(f64::total_cmp);
        // This is an eligibility test only. Never flatten a resolved offset.
        if cuts.iter().any(|&t| poly.eval(t).abs() > 1e-4) {
            return None;
        }
        let roots = poly.roots_between(0., 1., tol);
        let mut crossings = Vec::new();
        for w in cuts.windows(2) {
            let (l, r) = (poly.eval(w[0]), poly.eval(w[1]));
            if l.abs() > 2. * error && r.abs() > 2. * error && l.signum() != r.signum() {
                crossings.push(*roots.iter().find(|&&t| w[0] < t && t < w[1])?);
            }
        }
        cuts.extend(crossings);
        let step = arc.sweep.abs() / n as f64;
        let lo = (a.min(b) / step).floor() as usize + 1;
        let hi = (a.max(b) / step).ceil() as usize;
        if hi.saturating_sub(lo) > 512 {
            return None;
        }
        for i in lo..hi {
            let (s, c) = (arc.start + arc.sweep.signum() * step * i as f64).sin_cos();
            let [u, v, w, z] = points.map(|p| c * p.y - s * p.x);
            let ray = Poly::new([
                u,
                3. * (v - u),
                3. * (w - 2. * v + u),
                z - 3. * w + 3. * v - u,
            ]);
            if u.abs() <= error || z.abs() <= error {
                continue;
            }
            let hits = ray.roots_between(0., 1., tol);
            if hits.len() != 1 {
                return None;
            }
            cuts.push(hits[0]);
        }
        cuts.sort_by(f64::total_cmp);
        cuts.dedup_by(|a, b| (*a - *b).abs() <= tol);
        Some(cuts)
    }

    fn solve_arc(
        &self,
        arc: &ProjectedArc,
    ) -> Result<(Vec<ArcCrossing>, CubicBez, CubicBez, f64), &'static str> {
        let (coeff, bez, den, error) = self.radial_polynomial(arc)?;
        let (_, scale) = arc.crossing_frame().ok_or("degenerate_arc")?;
        let poly = Poly::new(coeff);
        let at = |t| projected(bez.eval(t), den.eval(t));
        let radial = |t| at(t).to_vec2().hypot() - 1.;
        // Even-multiplicity contacts can be absent from the sign-changing roots.
        let deriv = poly.deriv();
        let slope_at = |t| deriv.eval(t).abs() / den.eval(t).x.powi(2);
        let tol = 32. * f64::EPSILON;
        if deriv
            .roots_between(0., 1., tol)
            .iter()
            .any(|&t| radial(t).abs() <= error)
        {
            return Err("ambiguous_contact");
        }
        let mut roots = poly.roots_between(0., 1., tol).to_vec();
        for t in [0., 1.] {
            if radial(t).abs() <= error {
                let slope = slope_at(t);
                if slope <= error.sqrt() {
                    return Err("ambiguous_contact");
                }
                roots.retain(|r| (r - t).abs() > 4. * error / slope);
                roots.push(t);
            }
        }
        roots.sort_by(f64::total_cmp);
        let mut hits = Vec::new();
        let world = std::cell::OnceCell::new();
        for t in roots {
            let p = at(t);
            let mut delta = ((p.y.atan2(p.x) - arc.start) * arc.sweep.signum()).rem_euclid(TAU);
            if TAU - delta <= error {
                delta = 0.;
            }
            if delta > arc.sweep.abs() + error {
                continue;
            }
            if radial(t).abs() > error || slope_at(t) <= error.sqrt() {
                return Err("ambiguous_contact");
            }
            let angle = arc.start + arc.sweep.signum() * delta.min(arc.sweep.abs());
            let original = world
                .get_or_init(|| self.homogeneous(|p| p).map(|(xy, _)| xy))
                .as_ref()
                .map_err(|e| *e)?;
            let q = projected(original.eval(t), den.eval(t));
            let (x, y) = arc.point(angle);
            let residual = (x - q.x).hypot(y - q.y);
            if !residual.is_finite() || residual > 4. * scale * error {
                return Err("residual");
            }
            hits.push(ArcCrossing {
                local: t,
                parameter: lerp_parameter(self.domain[0], self.domain[1], t),
                angle,
                point: [q.x, q.y],
                residual,
            });
        }
        Ok((hits, bez, den, error))
    }

    pub fn arc_lens(&self, arc: &ProjectedArc) -> Result<ArcLens, &'static str> {
        let (hits, bez, den, error) = self.solve_arc(arc)?;
        let det = arc.det();
        let [first, last] = hits.as_slice() else {
            return Err("crossing_count");
        };
        let sweep = last.angle - first.angle;
        if sweep.abs() >= PI || sweep.abs() <= error.sqrt() {
            return Err("ambiguous_arc");
        }
        let piece = bez.subsegment(first.local..last.local);
        // Require monotonic progress along the common chord to exclude loops.
        let weights = den.subsegment(first.local..last.local);
        let [a, b, c, d] = [weights.p0, weights.p1, weights.p2, weights.p3];
        if [a, b, c, d].iter().any(|w| !(w.x > 0.)) {
            return Err("ill_conditioned");
        }
        let [p0, p1, p2, p3] = [
            projected(piece.p0, a),
            projected(piece.p1, b),
            projected(piece.p2, c),
            projected(piece.p3, d),
        ];
        let chord = p3 - p0;
        if [p1 - p0, p2 - p1, p3 - p2]
            .iter()
            .any(|v| v.dot(chord) <= 0.)
        {
            return Err("non_monotone");
        }
        let signed = if self.polynomial().is_some() {
            piece.signed_area()
        } else {
            let (correction, _) =
                rational_piece(bez, den, first.local, last.local).ok_or("uncertain_area")?;
            correction + 0.5 * p0.to_vec2().cross(p3.to_vec2())
        };
        let area = det.abs() * (signed - 0.5 * sweep).abs();
        if !area.is_finite() || area <= error * det.abs() {
            return Err("uncertain_area");
        }
        Ok(ArcLens {
            hits: [*first, *last],
            area,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kurbo::{Line, PathSeg};

    fn line(y: f64) -> SplineSpan {
        SplineSpan {
            index: 1,
            domain: [2., 6.],
            first_chord: 0,
            geometry: super::super::SpanGeometry::Polynomial(PathSeg::Line(Line::new(
                (-2., y),
                (2., y),
            ))),
        }
    }
    fn arc() -> ProjectedArc {
        ProjectedArc {
            center: (0., 0.),
            u: (1., 0.),
            v: (0., 1.),
            start: 0.,
            sweep: PI,
        }
    }

    #[test]
    fn crossing_inventory_keeps_only_finite_hits() {
        let quarter = ProjectedArc {
            sweep: PI / 2.,
            ..arc()
        };
        let hits = line(0.5).arc_crossings(&quarter).unwrap();
        assert_eq!(hits.len(), 1);
        assert!((hits[0].angle - PI / 6.).abs() < 1e-12);
        assert!(line(-0.5).arc_crossings(&quarter).unwrap().is_empty());
        assert!(line(1.).arc_crossings(&quarter).is_err());
        assert_eq!(line(0.5).arc_crossings(&arc()).unwrap().len(), 2);
    }

    #[test]
    fn finite_arc_and_analytic_segment() {
        let l = line(0.5).arc_lens(&arc()).unwrap();
        assert!((l.area - (PI / 3. - 3f64.sqrt() / 4.)).abs() < 1e-12);
        assert!((l.hits[0].parameter - (4. - 3f64.sqrt() / 2.)).abs() < 1e-12);
        let reverse = ProjectedArc {
            start: PI,
            sweep: -PI,
            ..arc()
        };
        assert!((line(0.5).arc_lens(&reverse).unwrap().area - l.area).abs() < 1e-12);
        assert!(line(0.5)
            .arc_lens(&ProjectedArc {
                sweep: PI / 2.,
                ..arc()
            })
            .is_err());
        assert!(line(-0.5).arc_lens(&arc()).is_err());
    }
    #[test]
    fn mirrored_ellipse_keeps_endpoint_and_original_parameter() {
        let y = 0.5;
        let start = -3f64.sqrt() / 2.;
        let world = |x: f64| Point::new(100. - 2. * x, -20. + 3. * y);
        let span = SplineSpan {
            geometry: super::super::SpanGeometry::Polynomial(PathSeg::Cubic(CubicBez::new(
                world(start),
                world(start + 0.7),
                world(start + 1.4),
                world(start + 2.1),
            ))),
            ..line(y)
        };
        let arc = ProjectedArc {
            center: (100., -20.),
            u: (-2., 0.),
            v: (0., 3.),
            ..arc()
        };
        let result = span.arc_lens(&arc).unwrap();
        assert_eq!(result.hits[0].local, 0.);
        assert!((result.hits[1].local - 3f64.sqrt() / 2.1).abs() < 1e-12);
        assert!((result.area - 6. * (PI / 3. - 3f64.sqrt() / 4.)).abs() < 1e-11);
    }

    #[test]
    fn weighted_quarter_and_conditioning() {
        let span = |w| SplineSpan {
            geometry: super::super::SpanGeometry::Weighted(Box::new([
                [1., 0., 1.],
                [1., 1., w],
                [0., 1., 1.],
            ])),
            ..line(0.)
        };
        let circle = span(0.5_f64.sqrt());
        let (end, area, length) = circle.measure_piece(0., 1.).unwrap();
        assert_eq!(end, [0., 1.]);
        assert!((area - (PI / 4. - 0.5)).abs() < 1e-14);
        assert!((length - PI / 2.).abs() < 1e-14);
        assert!(circle.arc_lens(&arc()).is_err());
        for w in [0., -1., f64::NAN] {
            assert!(span(w).arc_crossings(&arc()).is_err());
            assert!(span(w).measure_piece(0., 1.).is_none());
        }
        assert_eq!(span(1e18).arc_lens(&arc()).unwrap_err(), "ill_conditioned");
    }

    #[test]
    fn tangent_gap_and_narrow_lens() {
        assert!(line(1.).arc_lens(&arc()).is_err());
        assert!(line(1.000001).arc_lens(&arc()).is_err());
        assert!(line(0.9999).arc_lens(&arc()).unwrap().area > 0.);
        assert!(line(0.5)
            .arc_lens(&ProjectedArc {
                v: (1., 0.),
                ..arc()
            })
            .is_err());
    }
}
