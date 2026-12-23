//! Exact `kurbo::BezPath` curve extraction (circle/arc, SVD ellipse/elliptic arc,
//! exact clamped piecewise-cubic B-spline, and Walton–Meek G1 biarc bulge polyline)
//! plus compound fill loop outer/hole classification for vector PDF ingestion (PR-2).

use std::f64::consts::{PI, TAU};

use cad_kernel::curves::biarc::{cubic_to_bulge_segments, quad_to_bulge_segments};
use hayro_interpret::kurbo::{self, BezPath, CubicBez, PathEl, Point, QuadBez};
use nalgebra::DMatrix;

/// Tight radial tolerance for circle/arc fitting (0.1% of radius, >= 0.01 mm paper space).
/// Standard kappa-4 cubic Bézier circular arcs have max deviation ~0.027% of radius, so this
/// accepts all true PDF circles/arcs while rejecting even slightly eccentric ellipses (e.g. 0.98).
const CIRCLE_REL_TOL: f64 = 0.001;
const CIRCLE_ABS_TOL_MM: f64 = 0.01;
/// Radial tolerance for affine-transformed kappa-4 ellipses (0.2% of semi-major axis, >= 0.01 mm).
const ELLIPSE_REL_TOL: f64 = 0.002;
const ELLIPSE_ABS_TOL_MM: f64 = 0.01;
/// Default radial error bound (paper mm) when converting curves to G1 biarc bulge polylines.
pub(crate) const BIARC_MAX_ERROR_PAPER_MM: f64 = 0.01;

/// Curve export representation selectable via `cad.importPdf(..., { curveMode })`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PdfCurveMode {
    /// Emit exact native `CIRCLE`, `ARC`, `ELLIPSE`, and clamped degree-3 `SPLINE` entities.
    #[default]
    Native,
    /// Convert general cubic/quadratic Bézier chains into G1 `LWPOLYLINE` bulge segments.
    Biarc,
}

#[derive(Debug, Clone)]
pub(crate) enum FittedCurve {
    Circle {
        center: [f64; 2],
        radius: f64,
    },
    Arc {
        center: [f64; 2],
        radius: f64,
        start_rad: f64,
        end_rad: f64,
    },
    Ellipse {
        center: [f64; 2],
        major_axis: [f64; 2],
        ratio: f64,
        start_param: f64,
        end_param: f64,
    },
    Spline {
        control_points: Vec<[f64; 2]>,
        knots: Vec<f64>,
        closed: bool,
    },
    BulgePolyline {
        pts: Vec<[f64; 2]>,
        bulges: Vec<f64>,
        closed: bool,
    },
}

fn sample_bez(bez: &BezPath, tol: f64) -> Vec<[f64; 2]> {
    let mut pts = Vec::new();
    kurbo::flatten(bez.elements().iter().copied(), tol, |el| match el {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => {
            let pt = [p.x, p.y];
            if pts
                .last()
                .is_none_or(|prev: &[f64; 2]| (prev[0] - pt[0]).hypot(prev[1] - pt[1]) > 1e-5)
            {
                pts.push(pt);
            }
        }
        _ => {}
    });
    pts
}

fn circumcircle(p1: [f64; 2], p2: [f64; 2], p3: [f64; 2]) -> Option<(f64, f64, f64)> {
    let (ax, ay) = (p1[0], p1[1]);
    let (bx, by) = (p2[0], p2[1]);
    let (cx, cy) = (p3[0], p3[1]);
    let d = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
    if d.abs() < 1e-9 {
        return None;
    }
    let a2 = ax * ax + ay * ay;
    let b2 = bx * bx + by * by;
    let c2 = cx * cx + cy * cy;
    let ux = (a2 * (by - cy) + b2 * (cy - ay) + c2 * (ay - by)) / d;
    let uy = (a2 * (cx - bx) + b2 * (ax - cx) + c2 * (bx - ax)) / d;
    Some((ux, uy, (ux - ax).hypot(uy - ay)))
}

fn count_elements(sp: &[PathEl]) -> (usize, usize) {
    let mut curves = 0usize;
    let mut lines = 0usize;
    for el in sp {
        match el {
            PathEl::CurveTo(..) | PathEl::QuadTo(..) => curves += 1,
            PathEl::LineTo(_) => lines += 1,
            _ => {}
        }
    }
    (curves, lines)
}

fn cumulative_sweep(pts: &[[f64; 2]], center: [f64; 2]) -> f64 {
    let mut sweep = 0.0_f64;
    let mut prev = (pts[0][1] - center[1]).atan2(pts[0][0] - center[0]);
    for p in pts.iter().skip(1) {
        let ang = (p[1] - center[1]).atan2(p[0] - center[0]);
        let mut da = ang - prev;
        while da > PI {
            da -= TAU;
        }
        while da < -PI {
            da += TAU;
        }
        sweep += da;
        prev = ang;
    }
    sweep
}

/// Fit an exact circle or circular arc from cubic/quadratic Bézier segments with tight tolerance
/// (`0.1%` radial error) so ellipses are never misclassified as circles.
pub(crate) fn fit_circle_or_arc_exact(
    sp: &[PathEl],
    bez: &BezPath,
    explicit_closed: bool,
) -> Option<FittedCurve> {
    let (curve_count, line_count) = count_elements(sp);
    if curve_count == 0 || curve_count > 16 || line_count > 1 {
        return None;
    }
    let pts = sample_bez(bez, 0.005);
    if pts.len() < 5 {
        return None;
    }
    let first = pts[0];
    let last = *pts.last()?;
    let is_closed = explicit_closed || (first[0] - last[0]).hypot(first[1] - last[1]) <= 0.02;
    let (p1, p2, p3) = if is_closed {
        let n = pts.len();
        (pts[0], pts[n / 3], pts[(2 * n) / 3])
    } else {
        (pts[0], pts[pts.len() / 2], last)
    };
    let (cx, cy, r) = circumcircle(p1, p2, p3)?;
    if !r.is_finite() || r < 0.05 || r > 1e6 {
        return None;
    }
    let max_dev = pts
        .iter()
        .map(|p| ((p[0] - cx).hypot(p[1] - cy) - r).abs())
        .fold(0.0_f64, f64::max);
    if max_dev > (r * CIRCLE_REL_TOL).max(CIRCLE_ABS_TOL_MM) {
        return None;
    }
    let sweep = cumulative_sweep(&pts, [cx, cy]);
    if is_closed && sweep.abs() >= 340.0_f64.to_radians() {
        return Some(FittedCurve::Circle {
            center: [cx, cy],
            radius: r,
        });
    }
    if !is_closed
        && line_count == 0
        && sweep.abs() >= 10.0_f64.to_radians()
        && sweep.abs() < 355.0_f64.to_radians()
    {
        let a0 = (pts[0][1] - cy).atan2(pts[0][0] - cx).rem_euclid(TAU);
        let a1 = (last[1] - cy).atan2(last[0] - cx).rem_euclid(TAU);
        let (start_rad, end_rad) = if sweep > 0.0 { (a0, a1) } else { (a1, a0) };
        return Some(FittedCurve::Arc {
            center: [cx, cy],
            radius: r,
            start_rad,
            end_rad,
        });
    }
    None
}

/// Fit an ellipse or elliptic arc via centered/scaled `nalgebra` SVD algebraic conic regression.
pub(crate) fn fit_ellipse_exact(
    sp: &[PathEl],
    bez: &BezPath,
    explicit_closed: bool,
) -> Option<FittedCurve> {
    let (curve_count, line_count) = count_elements(sp);
    if curve_count == 0 || curve_count > 16 || line_count > 1 {
        return None;
    }
    let pts = sample_bez(bez, 0.005);
    if pts.len() < 10 {
        return None;
    }
    let n = pts.len() as f64;
    let mx = pts.iter().map(|p| p[0]).sum::<f64>() / n;
    let my = pts.iter().map(|p| p[1]).sum::<f64>() / n;
    let scale = pts
        .iter()
        .map(|p| (p[0] - mx).abs().max((p[1] - my).abs()))
        .fold(0.0_f64, f64::max);
    if !scale.is_finite() || scale < 0.05 || scale > 1e6 {
        return None;
    }

    let mut data = Vec::with_capacity(pts.len() * 6);
    for p in &pts {
        let u = (p[0] - mx) / scale;
        let v = (p[1] - my) / scale;
        data.extend_from_slice(&[u * u, u * v, v * v, u, v, 1.0]);
    }
    let mat = DMatrix::from_row_slice(pts.len(), 6, &data);
    let svd = mat.svd(false, true);
    let v_t = svd.v_t?;
    let coeffs = v_t.row(5);
    let (a, b, c, d, e, f) = (
        coeffs[0], coeffs[1], coeffs[2], coeffs[3], coeffs[4], coeffs[5],
    );
    let disc = b * b - 4.0 * a * c;
    if !disc.is_finite() || disc >= -1e-8 {
        return None;
    }
    // Canonical ellipse center in normalized coordinates.
    let u0 = (2.0 * c * d - b * e) / disc;
    let v0 = (2.0 * a * e - b * d) / disc;
    let numer = a * u0 * u0 + b * u0 * v0 + c * v0 * v0 - f;
    let theta = 0.5 * b.atan2(a - c);
    let (st, ct) = theta.sin_cos();
    let lam1 = a * ct * ct + b * st * ct + c * st * st;
    let lam2 = a * st * st - b * st * ct + c * ct * ct;
    if lam1.abs() < 1e-12 || lam2.abs() < 1e-12 {
        return None;
    }
    let r1_sq = numer / lam1;
    let r2_sq = numer / lam2;
    if !r1_sq.is_finite() || !r2_sq.is_finite() || r1_sq <= 0.0 || r2_sq <= 0.0 {
        return None;
    }
    let mut rx = r1_sq.sqrt() * scale;
    let mut ry = r2_sq.sqrt() * scale;
    let mut rot = theta;
    if ry > rx {
        std::mem::swap(&mut rx, &mut ry);
        rot += PI * 0.5;
    }
    let ratio = ry / rx;
    if !ratio.is_finite() || ratio <= 1e-3 || ratio > 1.0 + 1e-6 || rx > 1e6 {
        return None;
    }
    let ratio = ratio.min(1.0);
    let cx = mx + u0 * scale;
    let cy = my + v0 * scale;
    let (sr, cr) = rot.sin_cos();
    let tol = (rx * ELLIPSE_REL_TOL).max(ELLIPSE_ABS_TOL_MM);
    let mut angles = Vec::with_capacity(pts.len());
    for p in &pts {
        let dx = p[0] - cx;
        let dy = p[1] - cy;
        let lx = dx * cr + dy * sr;
        let ly = -dx * sr + dy * cr;
        let rad_norm = (lx / rx).hypot(ly / ry);
        if (rad_norm - 1.0).abs() * rx > tol {
            return None;
        }
        angles.push((ly / ry).atan2(lx / rx));
    }
    let mut sweep = 0.0_f64;
    let mut prev = angles[0];
    for &ang in angles.iter().skip(1) {
        let mut da = ang - prev;
        while da > PI {
            da -= TAU;
        }
        while da < -PI {
            da += TAU;
        }
        sweep += da;
        prev = ang;
    }
    let first = pts[0];
    let last = *pts.last()?;
    let is_closed = explicit_closed || (first[0] - last[0]).hypot(first[1] - last[1]) <= 0.02;
    let major_axis = [rx * cr, rx * sr];
    if is_closed && sweep.abs() >= 340.0_f64.to_radians() {
        return Some(FittedCurve::Ellipse {
            center: [cx, cy],
            major_axis,
            ratio,
            start_param: 0.0,
            end_param: TAU,
        });
    }
    if !is_closed
        && line_count == 0
        && sweep.abs() >= 10.0_f64.to_radians()
        && sweep.abs() < 355.0_f64.to_radians()
    {
        let t0 = angles[0].rem_euclid(TAU);
        let t1 = (*angles.last()?).rem_euclid(TAU);
        let (start_param, mut end_param) = if sweep > 0.0 { (t0, t1) } else { (t1, t0) };
        if end_param <= start_param {
            end_param += TAU;
        }
        return Some(FittedCurve::Ellipse {
            center: [cx, cy],
            major_axis,
            ratio,
            start_param,
            end_param: end_param.min(start_param + TAU),
        });
    }
    None
}

fn subpath_to_cubics(sp: &[PathEl], closed: bool) -> Vec<CubicBez> {
    let mut cubics = Vec::new();
    let mut cur: Option<Point> = None;
    let mut start: Option<Point> = None;
    for el in sp {
        match *el {
            PathEl::MoveTo(p) => {
                cur = Some(p);
                start = Some(p);
            }
            PathEl::LineTo(p) => {
                if let Some(p0) = cur {
                    if (p - p0).hypot() > 1e-6 {
                        let c1 = p0 + (p - p0) / 3.0;
                        let c2 = p0 + (p - p0) * (2.0 / 3.0);
                        cubics.push(CubicBez::new(p0, c1, c2, p));
                        cur = Some(p);
                    }
                }
            }
            PathEl::QuadTo(p1, p2) => {
                if let Some(p0) = cur {
                    cubics.push(QuadBez::new(p0, p1, p2).raise());
                    cur = Some(p2);
                }
            }
            PathEl::CurveTo(p1, p2, p3) => {
                if let Some(p0) = cur {
                    cubics.push(CubicBez::new(p0, p1, p2, p3));
                    cur = Some(p3);
                }
            }
            PathEl::ClosePath => {
                if let (Some(p0), Some(s)) = (cur, start) {
                    if (s - p0).hypot() > 1e-6 {
                        let c1 = p0 + (s - p0) / 3.0;
                        let c2 = p0 + (s - p0) * (2.0 / 3.0);
                        cubics.push(CubicBez::new(p0, c1, c2, s));
                        cur = Some(s);
                    }
                }
            }
        }
    }
    if closed {
        if let (Some(p0), Some(s)) = (cur, start) {
            if (s - p0).hypot() > 1e-6 {
                let c1 = p0 + (s - p0) / 3.0;
                let c2 = p0 + (s - p0) * (2.0 / 3.0);
                cubics.push(CubicBez::new(p0, c1, c2, s));
            }
        }
    }
    cubics
}

/// Convert any connected cubic/quadratic Bézier subpath into an exact clamped degree-3 B-spline
/// with multiplicity-3 interior knots (zero approximation error across every segment).
pub(crate) fn bez_to_clamped_cubic_spline(sp: &[PathEl], closed: bool) -> Option<FittedCurve> {
    let cubics = subpath_to_cubics(sp, closed);
    if cubics.is_empty() {
        return None;
    }
    let m = cubics.len();
    let mut cps = Vec::with_capacity(3 * m + 1);
    cps.push([cubics[0].p0.x, cubics[0].p0.y]);
    for c in &cubics {
        cps.push([c.p1.x, c.p1.y]);
        cps.push([c.p2.x, c.p2.y]);
        cps.push([c.p3.x, c.p3.y]);
    }
    let mut knots = Vec::with_capacity(3 * m + 5);
    knots.extend([0.0, 0.0, 0.0, 0.0]);
    for seg_idx in 1..m {
        let k = seg_idx as f64;
        knots.extend([k, k, k]);
    }
    let km = m as f64;
    knots.extend([km, km, km, km]);
    Some(FittedCurve::Spline {
        control_points: cps,
        knots,
        closed,
    })
}

/// Convert any cubic/quadratic Bézier subpath into a G1 bulge polyline via Walton–Meek biarcs.
pub(crate) fn bez_to_biarc_polyline(
    sp: &[PathEl],
    closed: bool,
    max_error: f64,
) -> Option<FittedCurve> {
    let cubics = subpath_to_cubics(sp, closed);
    if cubics.is_empty() {
        return None;
    }
    let mut pts = vec![[cubics[0].p0.x, cubics[0].p0.y]];
    let mut bulges = Vec::new();
    for c in cubics {
        let segs = if (c.p1 - c.p0).hypot() > 1e-9 || (c.p2 - c.p3).hypot() > 1e-9 {
            cubic_to_bulge_segments(c, max_error).ok()?
        } else {
            quad_to_bulge_segments(
                [c.p0.x, c.p0.y],
                [c.p1.x, c.p1.y],
                [c.p3.x, c.p3.y],
                max_error,
            )
            .ok()?
        };
        for seg in segs {
            bulges.push(seg.bulge);
            pts.push(seg.end);
        }
    }
    if closed && pts.len() >= 3 {
        let first = pts[0];
        if let Some(&last) = pts.last() {
            if (first[0] - last[0]).hypot(first[1] - last[1]) <= 1e-4 {
                pts.pop();
            }
        }
    } else {
        bulges.push(0.0);
    }
    if pts.len() < 2 || bulges.len() != pts.len() {
        return None;
    }
    Some(FittedCurve::BulgePolyline { pts, bulges, closed })
}

fn point_in_polygon(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = (poly[i][0], poly[i][1]);
        let (xj, yj) = (poly[j][0], poly[j][1]);
        let crosses = (yi > pt[1]) != (yj > pt[1]);
        if crosses && pt[0] < (xj - xi) * (pt[1] - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn polygon_abs_area(poly: &[[f64; 2]]) -> f64 {
    let mut sum = 0.0_f64;
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    (0.5 * sum).abs()
}

/// Classify compound fill loops into outer (`true`, `External`) vs hole (`false`, `Default`)
/// via even-odd nesting parity over enclosing strictly larger loops.
pub(crate) fn classify_loop_external_flags(loops: &[Vec<[f64; 2]>]) -> Vec<bool> {
    let areas: Vec<f64> = loops.iter().map(|l| polygon_abs_area(l)).collect();
    (0..loops.len())
        .map(|i| {
            let sample = loops[i][0];
            let mut depth = 0usize;
            for j in 0..loops.len() {
                if i != j && areas[j] > areas[i] + 1e-6 && point_in_polygon(sample, &loops[j]) {
                    depth += 1;
                }
            }
            depth % 2 == 0
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayro_interpret::kurbo::Affine;

    fn kappa_ellipse_path(rx: f64, ry: f64, rot_rad: f64) -> BezPath {
        const K: f64 = 0.552_284_749_830_793_6;
        let mut p = BezPath::new();
        p.move_to((rx, 0.0));
        p.curve_to((rx, ry * K), (rx * K, ry), (0.0, ry));
        p.curve_to((-rx * K, ry), (-rx, ry * K), (-rx, 0.0));
        p.curve_to((-rx, -ry * K), (-rx * K, -ry), (0.0, -ry));
        p.curve_to((rx * K, -ry), (rx, -ry * K), (rx, 0.0));
        p.close_path();
        Affine::rotate(rot_rad) * p
    }

    #[test]
    fn tight_circle_rejects_slight_ellipse_and_svd_fits_rotated_ellipse() {
        let ell = kappa_ellipse_path(40.0, 20.0, 0.5);
        let sp: Vec<PathEl> = ell.elements().iter().copied().collect();
        assert!(fit_circle_or_arc_exact(&sp, &ell, true).is_none());
        let fit = fit_ellipse_exact(&sp, &ell, true).expect("fit rotated ellipse");
        match fit {
            FittedCurve::Ellipse { major_axis, ratio, start_param, end_param, .. } => {
                assert!((major_axis[0].hypot(major_axis[1]) - 40.0).abs() < 0.05);
                assert!((ratio - 0.5).abs() < 0.005);
                assert!((start_param).abs() < 1e-9 && (end_param - TAU).abs() < 1e-9);
            }
            other => panic!("expected ellipse, got {other:?}"),
        }

        let circ = kappa_ellipse_path(25.0, 25.0, 0.0);
        let csp: Vec<PathEl> = circ.elements().iter().copied().collect();
        match fit_circle_or_arc_exact(&csp, &circ, true).expect("fit circle") {
            FittedCurve::Circle { radius, .. } => assert!((radius - 25.0).abs() < 0.05),
            other => panic!("expected circle, got {other:?}"),
        }
    }

    #[test]
    fn cubic_to_spline_exact_and_biarc_bounded() {
        let mut bez = BezPath::new();
        bez.move_to((0.0, 0.0));
        bez.curve_to((10.0, 25.0), (30.0, -15.0), (40.0, 10.0));
        let sp: Vec<PathEl> = bez.elements().iter().copied().collect();
        match bez_to_clamped_cubic_spline(&sp, false).expect("spline") {
            FittedCurve::Spline { control_points, knots, closed } => {
                assert!(!closed);
                assert_eq!(control_points.len(), 4);
                assert_eq!(knots, vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
            }
            other => panic!("expected spline, got {other:?}"),
        }
        match bez_to_biarc_polyline(&sp, false, 0.01).expect("biarc") {
            FittedCurve::BulgePolyline { pts, bulges, closed } => {
                assert!(!closed);
                assert_eq!(pts.len(), bulges.len());
                assert!(bulges.iter().any(|b| b.abs() > 1e-4));
            }
            other => panic!("expected bulge polyline, got {other:?}"),
        }
    }

    #[test]
    fn compound_fill_flags_distinguish_outer_and_hole() {
        let outer = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
        let hole = vec![[20.0, 20.0], [80.0, 20.0], [80.0, 80.0], [20.0, 80.0]];
        assert_eq!(classify_loop_external_flags(&[outer, hole]), vec![true, false]);
    }
}
