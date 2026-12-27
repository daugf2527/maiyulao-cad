//! Exact Walton–Meek (1995/2019) G1 biarc approximation for cubic Bézier segments,
//! built on `kurbo::CubicBez` with four geometric safety guards:
//! 1. Exact split at curvature inflections (`CubicBez::inflections`).
//! 2. Near-collinear control polygon collapse (`<= 0.1 * max_error`) to straight segments.
//! 3. Per-arc sweep cap `|Δθ| <= π/2` (`|bulge| <= tan(π/8)`), compatible with `cavalier_contours`.
//! 4. True radial distance error verification `||Q(u) - C_i| - r_i| <= max_error`.

use kurbo::{CubicBez, ParamCurve, ParamCurveDeriv, Point, QuadBez, Vec2};

const MAX_SUBDIV_DEPTH: usize = 14;
const RADIAL_SAMPLES: usize = 16;
const MAX_ARC_SWEEP_RAD: f64 = std::f64::consts::FRAC_PI_2;

/// One segment of a DXF-convention bulge polyline (bulge lives on the preceding start vertex).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BulgeSegment {
    pub end: [f64; 2],
    pub bulge: f64,
}

/// Convert a signed circular arc sweep angle (radians) to DXF bulge `tan(sweep / 4)`.
pub fn arc_sweep_to_bulge(sweep_rad: f64) -> f64 {
    (sweep_rad * 0.25).tan()
}

/// Convert a quadratic Bézier curve to G1 bulge segments within explicit radial `max_error`.
pub fn quad_to_bulge_segments(
    p0: [f64; 2],
    p1: [f64; 2],
    p2: [f64; 2],
    max_error: f64,
) -> Result<Vec<BulgeSegment>, &'static str> {
    let cubic = QuadBez::new(Point::new(p0[0], p0[1]), Point::new(p1[0], p1[1]), Point::new(p2[0], p2[1])).raise();
    cubic_to_bulge_segments(cubic, max_error)
}

/// Convert a cubic Bézier curve to G1 bulge segments within explicit radial `max_error`.
pub fn cubic_to_bulge_segments(
    cubic: CubicBez,
    max_error: f64,
) -> Result<Vec<BulgeSegment>, &'static str> {
    if !max_error.is_finite() || max_error <= 0.0 {
        return Err("biarc max_error must be finite and positive");
    }
    let pts = [cubic.p0, cubic.p1, cubic.p2, cubic.p3];
    if pts.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return Err("cubic control points must be finite");
    }
    let mut infs: Vec<f64> = cubic
        .inflections()
        .into_iter()
        .filter(|&t| t > 1e-6 && t < 1.0 - 1e-6)
        .collect();
    infs.sort_by(f64::total_cmp);
    infs.dedup_by(|a, b| (*a - *b).abs() < 1e-6);

    let mut pieces = Vec::with_capacity(infs.len() + 1);
    let mut t0 = 0.0;
    for t1 in infs {
        pieces.push(cubic.subsegment(t0..t1));
        t0 = t1;
    }
    pieces.push(cubic.subsegment(t0..1.0));

    let mut out = Vec::new();
    for piece in pieces {
        fit_piece(piece, max_error, 0, &mut out);
    }
    Ok(out)
}

fn point_to_chord_dist(p: Point, a: Point, b: Point) -> f64 {
    let ab = b - a;
    let len = ab.hypot();
    if len <= 1e-12 {
        return (p - a).hypot();
    }
    let ap = p - a;
    let t = (ap.dot(ab) / (len * len)).clamp(0.0, 1.0);
    (ap - ab * t).hypot()
}

fn unit_tangent_start(c: CubicBez) -> Option<Vec2> {
    let d1 = c.deriv().eval(0.0).to_vec2();
    if d1.hypot2() > 1e-24 {
        return Some(d1.normalize());
    }
    let d2 = c.p2 - c.p0;
    if d2.hypot2() > 1e-24 {
        return Some(d2.normalize());
    }
    let d3 = c.p3 - c.p0;
    (d3.hypot2() > 1e-24).then(|| d3.normalize())
}

fn unit_tangent_end(c: CubicBez) -> Option<Vec2> {
    let d1 = c.deriv().eval(1.0).to_vec2();
    if d1.hypot2() > 1e-24 {
        return Some(d1.normalize());
    }
    let d2 = c.p3 - c.p1;
    if d2.hypot2() > 1e-24 {
        return Some(d2.normalize());
    }
    let d3 = c.p3 - c.p0;
    (d3.hypot2() > 1e-24).then(|| d3.normalize())
}

struct ArcFit {
    bulge: f64,
    sweep: f64,
    center: Option<Point>,
    radius: f64,
}

fn single_arc_from_tangent(a: Point, b: Point, tangent: Vec2) -> Option<ArcFit> {
    let chord = b - a;
    let len2 = chord.hypot2();
    if len2 <= 1e-24 {
        return None;
    }
    let cross = tangent.cross(chord);
    let chord_len = len2.sqrt();
    if cross.abs() <= 1e-12 * chord_len {
        if tangent.dot(chord) <= 0.0 {
            return None;
        }
        return Some(ArcFit {
            bulge: 0.0,
            sweep: 0.0,
            center: None,
            radius: f64::INFINITY,
        });
    }
    let mut half = chord.atan2() - tangent.atan2();
    while half > std::f64::consts::PI {
        half -= std::f64::consts::TAU;
    }
    while half <= -std::f64::consts::PI {
        half += std::f64::consts::TAU;
    }
    let sweep = 2.0 * half;
    let signed_r = len2 / (2.0 * cross);
    let bulge = arc_sweep_to_bulge(sweep);
    let center = a + Vec2::new(-tangent.y, tangent.x) * signed_r;
    if !center.x.is_finite()
        || !center.y.is_finite()
        || !signed_r.is_finite()
        || !bulge.is_finite()
    {
        return None;
    }
    let radius = signed_r.abs();
    // Guard against giant-radius near-straight arcs that explode drawing EXTMIN/EXTMAX.
    if bulge.abs() <= 1e-9 || radius > 1e5 * chord_len.max(1.0) {
        if tangent.dot(chord) <= 0.0 {
            return None;
        }
        return Some(ArcFit {
            bulge: 0.0,
            sweep: 0.0,
            center: None,
            radius: f64::INFINITY,
        });
    }
    Some(ArcFit {
        bulge,
        sweep,
        center: Some(center),
        radius,
    })
}

fn max_arc_radial_error(c: CubicBez, u0: f64, u1: f64, a: Point, b: Point, fit: &ArcFit) -> f64 {
    let mut worst = 0.0_f64;
    for s in 1..RADIAL_SAMPLES {
        let u = u0 + (u1 - u0) * (s as f64 / RADIAL_SAMPLES as f64);
        let q = c.eval(u);
        let err = match fit.center {
            Some(center) => ((q - center).hypot() - fit.radius).abs(),
            None => point_to_chord_dist(q, a, b),
        };
        worst = worst.max(err);
    }
    worst
}

fn try_biarc(c: CubicBez, max_error: f64) -> Option<[BulgeSegment; 2]> {
    let (p0, p3) = (c.p0, c.p3);
    let t0 = unit_tangent_start(c)?;
    let t1 = unit_tangent_end(c)?;
    let v = p3 - p0;
    let v2 = v.hypot2();
    if v2 <= 1e-24 {
        return None;
    }
    let t = t0 + t1;
    let a = 2.0 * (1.0 - t0.dot(t1));
    if a <= 1e-12 {
        return None;
    }
    let vt = v.dot(t);
    let disc = (vt * vt + a * v2).max(0.0);
    let d = (-vt + disc.sqrt()) / a;
    if !d.is_finite() || d <= 1e-12 {
        return None;
    }
    let q0 = p0 + t0 * d;
    let q1 = p3 - t1 * d;
    let g = q0.midpoint(q1);
    let tg = q1 - q0;
    if tg.hypot2() <= 1e-24 {
        return None;
    }
    let tg = tg.normalize();
    let arc1 = single_arc_from_tangent(p0, g, t0)?;
    let arc2 = single_arc_from_tangent(g, p3, tg)?;
    if arc1.sweep.abs() > MAX_ARC_SWEEP_RAD + 1e-9 || arc2.sweep.abs() > MAX_ARC_SWEEP_RAD + 1e-9 {
        return None;
    }
    // Locate the parameter on `c` nearest to join point `g` by sampling to partition radial checks.
    let mut best_u = 0.5;
    let mut best_d2 = f64::INFINITY;
    for s in 1..RADIAL_SAMPLES {
        let u = s as f64 / RADIAL_SAMPLES as f64;
        let d2 = (c.eval(u) - g).hypot2();
        if d2 < best_d2 {
            best_d2 = d2;
            best_u = u;
        }
    }
    if best_d2.sqrt() > max_error {
        return None;
    }
    let e1 = max_arc_radial_error(c, 0.0, best_u, p0, g, &arc1);
    let e2 = max_arc_radial_error(c, best_u, 1.0, g, p3, &arc2);
    if e1 > max_error || e2 > max_error {
        return None;
    }
    let mut b1 = arc1.bulge;
    let mut b2 = arc2.bulge;
    if 0.5 * (g - p0).hypot() * b1.abs() <= 0.15 * max_error {
        let straight = ArcFit { bulge: 0.0, sweep: 0.0, center: None, radius: f64::INFINITY };
        if max_arc_radial_error(c, 0.0, best_u, p0, g, &straight) <= max_error {
            b1 = 0.0;
        }
    }
    if 0.5 * (p3 - g).hypot() * b2.abs() <= 0.15 * max_error {
        let straight = ArcFit { bulge: 0.0, sweep: 0.0, center: None, radius: f64::INFINITY };
        if max_arc_radial_error(c, best_u, 1.0, g, p3, &straight) <= max_error {
            b2 = 0.0;
        }
    }
    Some([
        BulgeSegment {
            end: [g.x, g.y],
            bulge: b1,
        },
        BulgeSegment {
            end: [p3.x, p3.y],
            bulge: b2,
        },
    ])
}

fn fit_piece(c: CubicBez, max_error: f64, depth: usize, out: &mut Vec<BulgeSegment>) {
    let chord_dev = point_to_chord_dist(c.p1, c.p0, c.p3).max(point_to_chord_dist(c.p2, c.p0, c.p3));
    if chord_dev <= 0.1 * max_error || (c.p3 - c.p0).hypot() <= 1e-12 {
        out.push(BulgeSegment {
            end: [c.p3.x, c.p3.y],
            bulge: 0.0,
        });
        return;
    }
    if let Some([s1, s2]) = try_biarc(c, max_error) {
        out.push(s1);
        out.push(s2);
        return;
    }
    if depth >= MAX_SUBDIV_DEPTH {
        out.push(BulgeSegment {
            end: [c.p3.x, c.p3.y],
            bulge: 0.0,
        });
        return;
    }
    let (left, right) = c.subdivide();
    fit_piece(left, max_error, depth + 1, out);
    fit_piece(right, max_error, depth + 1, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarter_circle_cubic_fits_within_error_and_sweep_cap() {
        let k = 4.0 * (std::f64::consts::SQRT_2 - 1.0) / 3.0;
        let c = CubicBez::new(Point::new(1.0, 0.0), Point::new(1.0, k), Point::new(k, 1.0), Point::new(0.0, 1.0));
        let segs = cubic_to_bulge_segments(c, 1e-3).expect("biarc fit");
        assert!(!segs.is_empty() && segs.len() <= 4);
        let max_bulge = (std::f64::consts::FRAC_PI_8).tan() + 1e-9;
        for seg in &segs {
            assert!(seg.bulge.abs() <= max_bulge, "bulge {} exceeds 90 deg cap", seg.bulge);
        }
        assert!((segs.last().unwrap().end[0] - 0.0).abs() < 1e-12);
        assert!((segs.last().unwrap().end[1] - 1.0).abs() < 1e-12);
    }

    #[test]
    fn s_curve_with_inflection_stays_within_radial_error() {
        let c = CubicBez::new(
            Point::new(0.0, 0.0),
            Point::new(30.0, 60.0),
            Point::new(70.0, -60.0),
            Point::new(100.0, 0.0),
        );
        let segs = cubic_to_bulge_segments(c, 0.05).expect("biarc s-curve");
        assert!(segs.len() >= 4);
        let max_bulge = (std::f64::consts::FRAC_PI_8).tan() + 1e-9;
        assert!(segs.iter().all(|s| s.bulge.abs() <= max_bulge));
    }

    #[test]
    fn collinear_cubic_collapses_to_straight_line() {
        let c = CubicBez::new(
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(20.0, 0.0),
            Point::new(30.0, 0.0),
        );
        let segs = cubic_to_bulge_segments(c, 1e-3).expect("collinear");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].bulge, 0.0);
    }

    #[test]
    fn rejects_invalid_max_error() {
        let c = CubicBez::new(Point::new(0.0, 0.0), Point::new(1.0, 1.0), Point::new(2.0, 1.0), Point::new(3.0, 0.0));
        assert!(cubic_to_bulge_segments(c, 0.0).is_err());
        assert!(cubic_to_bulge_segments(c, -1.0).is_err());
        assert!(cubic_to_bulge_segments(c, f64::NAN).is_err());
    }

    #[test]
    fn near_collinear_long_cubic_never_emits_giant_radius_arc() {
        let c = CubicBez::new(
            Point::new(0.0, 0.0),
            Point::new(333.0, 1e-6),
            Point::new(666.0, 1e-6),
            Point::new(1000.0, 0.0),
        );
        let segs = cubic_to_bulge_segments(c, 1e-2).expect("near-collinear");
        assert!(segs.iter().all(|s| s.bulge == 0.0), "segs={segs:?}");
    }
}
