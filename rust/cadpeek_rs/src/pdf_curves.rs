//! Exact `kurbo::BezPath` curve extraction (circle/arc, SVD ellipse/elliptic arc,
//! exact clamped piecewise-cubic B-spline, and Walton–Meek G1 biarc bulge polyline)
//! plus compound fill loop outer/hole classification for vector PDF ingestion (PR-2).

use std::f64::consts::{PI, TAU};

use cad_kernel::curves::biarc::{cubic_to_bulge_segments, quad_to_bulge_segments};
use hayro_interpret::kurbo::{self, BezPath, CubicBez, PathEl, Point, QuadBez};
use nalgebra::{DMatrix, Matrix3, Vector3};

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

/// Taubin algebraic circle fit using all sampled points (zero short-arc bias).
fn fit_circle_taubin(pts: &[[f64; 2]]) -> Option<(f64, f64, f64)> {
    let n = pts.len() as f64;
    let mx = pts.iter().map(|p| p[0]).sum::<f64>() / n;
    let my = pts.iter().map(|p| p[1]).sum::<f64>() / n;
    let s = (pts
        .iter()
        .map(|p| (p[0] - mx).powi(2) + (p[1] - my).powi(2))
        .sum::<f64>()
        / n)
        .sqrt();
    if !s.is_finite() || s < 1e-6 {
        return None;
    }
    let (mut m_uu, mut m_vv, mut m_uv, mut m_uz, mut m_vz, mut m_zz) =
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for p in pts {
        let u = (p[0] - mx) / s;
        let v = (p[1] - my) / s;
        let z = u * u + v * v;
        m_uu += u * u;
        m_vv += v * v;
        m_uv += u * v;
        m_uz += u * z;
        m_vz += v * z;
        m_zz += z * z;
    }
    m_uu /= n;
    m_vv /= n;
    m_uv /= n;
    m_uz /= n;
    m_vz /= n;
    m_zz /= n;

    let m_z = m_uu + m_vv;
    let cov_xy = m_uu * m_vv - m_uv * m_uv;
    let var_z = m_zz - m_z * m_z;
    let a3 = 4.0 * m_z;
    let a2 = -3.0 * m_z * m_z - m_zz;
    let a1 = var_z * m_z + 4.0 * cov_xy * m_z - m_uz * m_uz - m_vz * m_vz;
    let a0 = m_uz * (m_uz * m_vv - m_vz * m_uv) + m_vz * (m_vz * m_uu - m_uz * m_uv) - var_z * cov_xy;

    let mut eta = 0.0_f64;
    for _ in 0..20 {
        let y = ((a3 * eta + a2) * eta + a1) * eta + a0;
        if y.abs() <= 1e-12 {
            break;
        }
        let dy = (3.0 * a3 * eta + 2.0 * a2) * eta + a1;
        if !dy.is_finite() || dy.abs() <= 1e-14 {
            break;
        }
        let delta = y / dy;
        let next = (eta - delta).max(0.0);
        if (next - eta).abs() <= 1e-12 || delta.abs() <= 1e-12 {
            eta = next;
            break;
        }
        eta = next;
    }
    let det = (m_uu - eta) * (m_vv - eta) - m_uv * m_uv;
    if !det.is_finite() || det.abs() <= 1e-12 {
        return None;
    }
    let uc = (m_uz * (m_vv - eta) - m_vz * m_uv) / (2.0 * det);
    let vc = (m_vz * (m_uu - eta) - m_uz * m_uv) / (2.0 * det);
    let r = s * (uc * uc + vc * vc + m_z).max(0.0).sqrt();
    if !uc.is_finite() || !vc.is_finite() || !r.is_finite() {
        return None;
    }
    Some((mx + uc * s, my + vc * s, r))
}

fn solve_cubic_real_roots(c2: f64, c1: f64, c0: f64) -> Vec<f64> {
    let p = c1 - c2 * c2 / 3.0;
    let q = (-2.0 * c2 * c2 * c2 + 9.0 * c2 * c1 - 27.0 * c0) / 27.0;
    let disc = (q * 0.5).powi(2) + (p / 3.0).powi(3);
    let shift = c2 / 3.0;
    let mut roots = if disc > 0.0 {
        let sd = disc.sqrt();
        vec![(-0.5 * q + sd).cbrt() + (-0.5 * q - sd).cbrt() + shift]
    } else {
        let r = (-p / 3.0).max(0.0).sqrt();
        if r <= 1e-15 {
            vec![shift]
        } else {
            let phi = ((-q * 0.5) / (r * r * r)).clamp(-1.0, 1.0).acos();
            (0..3)
                .map(|k| 2.0 * r * ((phi + TAU * (k as f64)) / 3.0).cos() + shift)
                .collect()
        }
    };
    for root in &mut roots {
        for _ in 0..4 {
            let f = ((*root - c2) * *root + c1) * *root - c0;
            let df = (3.0 * *root - 2.0 * c2) * *root + c1;
            if df.abs() <= 1e-14 {
                break;
            }
            *root -= f / df;
        }
    }
    roots
}

struct ConicCoeffs {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

/// Halir & Flusser (1998) constrained direct least-squares ellipse fit guaranteeing `b^2 - 4ac < 0`.
fn fit_ellipse_halir_flusser(norm_uv: &[[f64; 2]]) -> Option<ConicCoeffs> {
    let mut s1 = Matrix3::<f64>::zeros();
    let mut s2 = Matrix3::<f64>::zeros();
    let mut s3 = Matrix3::<f64>::zeros();
    for &[u, v] in norm_uv {
        let d1 = Vector3::new(u * u, u * v, v * v);
        let d2 = Vector3::new(u, v, 1.0);
        s1 += d1 * d1.transpose();
        s2 += d1 * d2.transpose();
        s3 += d2 * d2.transpose();
    }
    let s3_inv = s3.try_inverse()?;
    let t = -(s3_inv * s2.transpose());
    let m_raw = s1 + s2 * t;
    let m = Matrix3::from_rows(&[
        m_raw.row(2) * 0.5,
        -m_raw.row(1),
        m_raw.row(0) * 0.5,
    ]);
    let c2 = m.trace();
    let c1 = (m[(0, 0)] * m[(1, 1)] - m[(0, 1)] * m[(1, 0)])
        + (m[(0, 0)] * m[(2, 2)] - m[(0, 2)] * m[(2, 0)])
        + (m[(1, 1)] * m[(2, 2)] - m[(1, 2)] * m[(2, 1)]);
    let c0 = m.determinant();
    let mut best: Option<(f64, Vector3<f64>)> = None;
    for lam in solve_cubic_real_roots(c2, c1, c0) {
        let shifted = m - Matrix3::identity() * lam;
        let Some(v_t) = shifted.svd(false, true).v_t else {
            continue;
        };
        let row = v_t.row(2);
        let a1 = Vector3::new(row[0], row[1], row[2]);
        let cond = 4.0 * a1.x * a1.z - a1.y * a1.y;
        if cond <= 1e-12 || !cond.is_finite() {
            continue;
        }
        let residual = (shifted * a1).norm();
        if best.is_none_or(|(r, _)| residual < r) {
            best = Some((residual, a1 / cond.sqrt()));
        }
    }
    let (_, a1) = best?;
    let a2 = t * a1;
    Some(ConicCoeffs {
        a: a1.x,
        b: a1.y,
        c: a1.z,
        d: a2.x,
        e: a2.y,
        f: a2.z,
    })
}

/// Only refine paths which match kurbo's circular cubic construction, including
/// every control point. A tolerance of one radius requests one cubic per quadrant
/// from kurbo. The comparison itself uses the existing relative fit tolerance.
fn matches_circular_cubics(arc: kurbo::Arc, segments: &[PathEl]) -> bool {
    let tol = arc.radii.x * CIRCLE_REL_TOL;
    let mut expected = arc.append_iter(arc.radii.x);
    for segment in segments {
        let (PathEl::CurveTo(a, b, c), Some(PathEl::CurveTo(x, y, z))) = (segment, expected.next())
        else {
            return false;
        };
        if !(a.distance(x) <= tol && b.distance(y) <= tol && c.distance(z) <= tol) {
            return false;
        }
    }
    expected.next().is_none()
}

/// Four quadrant anchors determine the center and radius without the
/// approximation error between anchors. Open arcs have no opposite pairs.
fn circular_cubic_geometry(sp: &[PathEl]) -> Option<kurbo::Arc> {
    let (PathEl::MoveTo(start), segments) = sp.split_first()? else {
        return None;
    };
    let segments = segments.strip_suffix(&[PathEl::ClosePath]).unwrap_or(segments);
    let [PathEl::CurveTo(_, _, b), PathEl::CurveTo(_, _, c),
        PathEl::CurveTo(_, _, d), PathEl::CurveTo(_, _, end)] = segments else {
        return None;
    };
    if start != end {
        return None;
    }
    let center = start.midpoint(*c).midpoint(b.midpoint(*d));
    let radius = (start.distance(*c) + b.distance(*d)) / 4.0;
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let radial = *start - center;
    let sweep = TAU.copysign(radial.cross(*b - center));
    let arc = kurbo::Arc::new(center, (radius, radius), radial.atan2(), sweep, 0.0);
    matches_circular_cubics(arc, segments).then_some(arc)
}

/// Keep the sampled fit as the acceptance gate for all circle and arc candidates.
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
    let fit = fit_circle_taubin(&pts).or_else(|| circumcircle(p1, p2, p3))?;
    let accepted = checked_circular_fit(&pts, fit, is_closed, line_count)?;
    let refined = circular_cubic_geometry(sp).and_then(|arc| {
        let candidate = (arc.center.x, arc.center.y, arc.radii.x);
        checked_circular_fit(&pts, candidate, is_closed, line_count)
    });
    Some(refined.unwrap_or(accepted))
}

fn checked_circular_fit(
    pts: &[[f64; 2]],
    (cx, cy, r): (f64, f64, f64),
    is_closed: bool,
    line_count: usize,
) -> Option<FittedCurve> {
    let last = *pts.last()?;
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
    let sweep = cumulative_sweep(pts, [cx, cy]);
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
        let chord = (pts[0][0] - last[0]).hypot(pts[0][1] - last[1]);
        let sagitta = r * (1.0 - (0.5 * sweep.abs().min(PI)).cos());
        if sagitta <= CIRCLE_ABS_TOL_MM || r > 1e4 * chord.max(1.0) {
            return None;
        }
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

    let norm_uv: Vec<[f64; 2]> = pts
        .iter()
        .map(|p| [(p[0] - mx) / scale, (p[1] - my) / scale])
        .collect();
    let ConicCoeffs { a, b, c, d, e, f } = match fit_ellipse_halir_flusser(&norm_uv) {
        Some(coeffs) => coeffs,
        None => {
            let mut data = Vec::with_capacity(norm_uv.len() * 6);
            for &[u, v] in &norm_uv {
                data.extend_from_slice(&[u * u, u * v, v * v, u, v, 1.0]);
            }
            let mat = DMatrix::from_row_slice(norm_uv.len(), 6, &data);
            let svd = mat.svd(false, true);
            let v_t = svd.v_t?;
            let coeffs = v_t.row(5);
            ConicCoeffs {
                a: coeffs[0],
                b: coeffs[1],
                c: coeffs[2],
                d: coeffs[3],
                e: coeffs[4],
                f: coeffs[5],
            }
        }
    };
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

/// Most knots a single exported degree-3 `SPLINE` may carry. LibreDWG's decoder (`dwg.spec`,
/// SPLINE and the HATCH spline edge alike) rejects `num_knots > 10000` as out of bounds and drops
/// the entity, so a longer Bézier chain is written as several splines instead (#1285).
pub(crate) const MAX_SPLINE_KNOTS: usize = 10_000;
/// Cubic segments per spline: `m` segments need `3m + 1` control points and `3m + 5` knots.
const MAX_SPLINE_CUBICS: usize = (MAX_SPLINE_KNOTS - 5) / 3;

/// Convert any connected cubic/quadratic Bézier subpath into exact clamped degree-3 B-splines
/// with multiplicity-3 interior knots (zero approximation error across every segment).
///
/// A chain longer than `MAX_SPLINE_CUBICS` segments is cut at segment boundaries into
/// consecutive open splines that share their joint control point, so the curve is unchanged and
/// every spline stays within `MAX_SPLINE_KNOTS`. Only an uncut spline keeps `closed`.
pub(crate) fn bez_to_clamped_cubic_splines(sp: &[PathEl], closed: bool) -> Vec<FittedCurve> {
    let cubics = subpath_to_cubics(sp, closed);
    let chunked = cubics.len() > MAX_SPLINE_CUBICS;
    cubics
        .chunks(MAX_SPLINE_CUBICS)
        .map(|run| clamped_cubic_spline(run, closed && !chunked))
        .collect()
}

fn clamped_cubic_spline(cubics: &[CubicBez], closed: bool) -> FittedCurve {
    let m = cubics.len();
    let mut cps = Vec::with_capacity(3 * m + 1);
    cps.push([cubics[0].p0.x, cubics[0].p0.y]);
    for c in cubics {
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
    FittedCurve::Spline {
        control_points: cps,
        knots,
        closed,
    }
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

/// Convert the same nesting used for CAD hatch metadata to DWG external flags.
pub(crate) fn classify_loop_external_flags(loops: &[Vec<[f64; 2]>]) -> Vec<bool> {
    cad_kernel::entity_geom::hatch::loop_nesting(loops)
        .into_iter()
        .map(|entry| entry.is_some_and(|ring| ring.is_external()))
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

    /// A wavy open chain of `n` cubic segments around `origin`, scaled by `s`.
    fn wave_chain(n: usize, origin: (f64, f64), s: f64) -> Vec<PathEl> {
        let mut bez = BezPath::new();
        bez.move_to((origin.0, origin.1));
        for i in 0..n {
            let x0 = origin.0 + i as f64 * s;
            let amp = if i % 2 == 0 { 0.4 * s } else { -0.4 * s };
            bez.curve_to(
                (x0 + 0.3 * s, origin.1 + amp),
                (x0 + 0.7 * s, origin.1 - amp),
                (x0 + s, origin.1 + 0.1 * s * (i % 3) as f64),
            );
        }
        bez.elements().to_vec()
    }

    fn spline_parts(c: &FittedCurve) -> (&[[f64; 2]], &[f64], bool) {
        match c {
            FittedCurve::Spline { control_points, knots, closed } => {
                (control_points.as_slice(), knots.as_slice(), *closed)
            }
            other => panic!("expected spline, got {other:?}"),
        }
    }

    #[test]
    fn long_bezier_chain_splits_into_splines_within_libredwg_knot_limit_1285() {
        // Largest uncut chain: one spline at the knot limit, closed flag kept.
        // The closing segment of a closed chain counts too: `cap - 1` drawn + 1 closing = cap.
        let at_cap = bez_to_clamped_cubic_splines(&wave_chain(MAX_SPLINE_CUBICS - 1, (0.0, 0.0), 1.0), true);
        assert_eq!(at_cap.len(), 1);
        let (cps, knots, closed) = spline_parts(&at_cap[0]);
        assert!(closed, "an uncut closed chain stays one closed spline");
        assert!(knots.len() <= MAX_SPLINE_KNOTS);
        assert_eq!(knots.len(), cps.len() + 4);

        // One segment over the cap, and the 3848-segment chain seen on the WSDOT drawing.
        for n in [MAX_SPLINE_CUBICS + 1, 3848, 3 * MAX_SPLINE_CUBICS + 7] {
            for (origin, s) in [((0.0, 0.0), 1e-3), ((0.0, 0.0), 1.0), ((5e6, 3e6), 1e4)] {
                let sp = wave_chain(n, origin, s);
                let parts = bez_to_clamped_cubic_splines(&sp, false);
                assert_eq!(parts.len(), n.div_ceil(MAX_SPLINE_CUBICS), "n={n}");
                let mut joined: Vec<[f64; 2]> = Vec::new();
                let mut segs = 0usize;
                for part in &parts {
                    let (cps, knots, closed) = spline_parts(part);
                    assert!(!closed);
                    assert!(knots.len() <= MAX_SPLINE_KNOTS, "n={n}: {} knots", knots.len());
                    assert_eq!(knots.len(), cps.len() + 4);
                    assert!(knots.windows(2).all(|w| w[0] <= w[1]));
                    if let Some(&last) = joined.last() {
                        // Consecutive splines meet exactly at their shared control point.
                        assert_eq!(last, cps[0]);
                        joined.extend_from_slice(&cps[1..]);
                    } else {
                        joined.extend_from_slice(cps);
                    }
                    segs += (cps.len() - 1) / 3;
                }
                assert_eq!(segs, n);
                // Bit-identical to the uncut control polygon: the cut changes no geometry.
                let mut whole = vec![[origin.0, origin.1]];
                for el in &sp {
                    if let PathEl::CurveTo(a, b, c) = el {
                        whole.extend([[a.x, a.y], [b.x, b.y], [c.x, c.y]]);
                    }
                }
                assert_eq!(joined, whole, "n={n} s={s}");
            }
        }
    }

    #[test]
    fn closed_long_chain_cut_into_open_splines_still_returns_to_start_1285() {
        let sp = wave_chain(MAX_SPLINE_CUBICS + 50, (10.0, 20.0), 1.0);
        let parts = bez_to_clamped_cubic_splines(&sp, true);
        assert_eq!(parts.len(), 2);
        let (first, _, c0) = spline_parts(&parts[0]);
        let (last, _, c1) = spline_parts(&parts[1]);
        assert!(!c0 && !c1, "a cut chain is written as open pieces");
        assert_eq!(first[0], [10.0, 20.0]);
        assert_eq!(*last.last().unwrap(), [10.0, 20.0], "closing segment is kept");
    }

    #[test]
    fn empty_subpath_yields_no_spline() {
        assert!(bez_to_clamped_cubic_splines(&[PathEl::MoveTo(Point::new(1.0, 1.0))], false).is_empty());
    }

    #[test]
    fn cubic_to_spline_exact_and_biarc_bounded() {
        let mut bez = BezPath::new();
        bez.move_to((0.0, 0.0));
        bez.curve_to((10.0, 25.0), (30.0, -15.0), (40.0, 10.0));
        let sp: Vec<PathEl> = bez.elements().iter().copied().collect();
        let splines = bez_to_clamped_cubic_splines(&sp, false);
        assert_eq!(splines.len(), 1);
        match splines.into_iter().next().expect("spline") {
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
    fn compound_fill_flags_preserve_tiny_holes_and_empty_positions() {
        let outer = vec![[0., 0.], [0.0008, 0.], [0.0008, 0.0008], [0., 0.0008]];
        let hole = vec![[0.0001, 0.0001], [0.0006, 0.0001], [0.0006, 0.0006]];
        assert_eq!(classify_loop_external_flags(&[hole, vec![], outer]), [false, false, true]);
    }

    #[test]
    fn compound_fill_flags_distinguish_outer_and_hole() {
        let outer = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
        let hole = vec![[20.0, 20.0], [80.0, 20.0], [80.0, 80.0], [20.0, 80.0]];
        assert_eq!(classify_loop_external_flags(&[outer, hole]), vec![true, false]);
    }

    #[test]
    fn circular_cubic_anchors_preserve_mirrored_radius() {
        let center = Point::new(123.0, -56.0);
        for scale in [1.0, -1.0] {
            let transform =
                Affine::translate(center.to_vec2()) * Affine::scale_non_uniform(scale, 1.0);
            let circle = transform * kappa_ellipse_path(25.0, 25.0, 0.7);
            let Some(FittedCurve::Circle { center: xy, radius }) =
                fit_circle_or_arc_exact(circle.elements(), &circle, true)
            else {
                panic!("expected circle");
            };
            assert!(center.distance(Point::from((xy[0], xy[1]))) < 1e-10);
            assert!((radius - 25.0).abs() < 1e-10);
            assert!(circular_cubic_geometry(&circle.elements()[..2]).is_none());
        }
    }

    #[test]
    fn circular_cubic_refinement_checks_controls_closure_and_anisotropic_scale() {
        let ellipse = kappa_ellipse_path(25.0, 24.5, 0.7);
        assert!(circular_cubic_geometry(ellipse.elements()).is_none());
        assert!(circular_cubic_geometry(&ellipse.elements()[..2]).is_none());
        let circle = kappa_ellipse_path(25.0, 25.0, 0.0);
        let mut path = circle.elements().to_vec();
        assert!(circular_cubic_geometry(&path[..5]).is_some());
        if let PathEl::CurveTo(_, _, end) = &mut path[4] {
            end.x += 1.0;
        }
        assert!(circular_cubic_geometry(&path).is_none());
        path[4] = circle.elements()[4];
        if let PathEl::CurveTo(a, b, _) = &mut path[1] {
            // Keep both endpoints and the t=1/2 point unchanged.
            a.x += 1.0;
            b.x -= 1.0;
        }
        assert!(circular_cubic_geometry(&path).is_none());
        assert!(circular_cubic_geometry(&path[..2]).is_none());
    }

    #[test]
    fn taubin_recovers_quantized_short_arc() {
        let r = 80.0_f64;
        let sweep = 35.0_f64.to_radians();
        let half = sweep * 0.5;
        let mut bez = BezPath::new();
        let k = (4.0 / 3.0) * (half * 0.5).tan();
        let p0 = (r * (-half).cos(), r * (-half).sin());
        let p3 = (r * half.cos(), r * half.sin());
        let q = |v: f64| (v * 500.0).round() / 500.0; // simulate 0.002 mm quantization jitter
        bez.move_to((q(p0.0), q(p0.1)));
        bez.curve_to(
            (q(p0.0 - k * p0.1), q(p0.1 + k * p0.0)),
            (q(p3.0 + k * p3.1), q(p3.1 - k * p3.0)),
            (q(p3.0), q(p3.1)),
        );
        let sp: Vec<PathEl> = bez.elements().iter().copied().collect();
        match fit_circle_or_arc_exact(&sp, &bez, false).expect("fit quantized 35deg arc") {
            FittedCurve::Arc { center, radius, .. } => {
                assert!((radius - r).abs() < 0.25, "r={radius}");
                assert!(center[0].hypot(center[1]) < 0.25, "center={center:?}");
            }
            other => panic!("expected arc, got {other:?}"),
        }
    }

    #[test]
    fn halir_flusser_recovers_short_elliptic_arc() {
        let (rx, ry) = (60.0_f64, 24.0_f64);
        let rot = 0.4_f64;
        let (t0, t1) = (0.3_f64, 0.3_f64 + 25.0_f64.to_radians());
        let (sr, cr) = rot.sin_cos();
        let pt = |t: f64| {
            let (lx, ly) = (rx * t.cos(), ry * t.sin());
            (lx * cr - ly * sr + 10.0, lx * sr + ly * cr - 5.0)
        };
        let dpt = |t: f64| {
            let (lx, ly) = (-rx * t.sin(), ry * t.cos());
            (lx * cr - ly * sr, lx * sr + ly * cr)
        };
        let k = (4.0 / 3.0) * ((t1 - t0) * 0.25).tan();
        let mut bez = BezPath::new();
        let p0 = pt(t0);
        let d0 = dpt(t0);
        let p3 = pt(t1);
        let d3 = dpt(t1);
        bez.move_to(p0);
        bez.curve_to(
            (p0.0 + k * d0.0, p0.1 + k * d0.1),
            (p3.0 - k * d3.0, p3.1 - k * d3.1),
            p3,
        );
        let sp: Vec<PathEl> = bez.elements().iter().copied().collect();
        match fit_ellipse_exact(&sp, &bez, false).expect("fit 25deg elliptic arc") {
            FittedCurve::Ellipse { center, major_axis, ratio, .. } => {
                assert!((center[0] - 10.0).hypot(center[1] + 5.0) < 1.0, "center={center:?}");
                assert!((major_axis[0].hypot(major_axis[1]) - rx).abs() < 1.0, "major={major_axis:?}");
                assert!((ratio - ry / rx).abs() < 0.03, "ratio={ratio}");
            }
            other => panic!("expected ellipse, got {other:?}"),
        }
    }

    #[test]
    fn near_straight_long_cubic_rejects_giant_radius_arc_fit() {
        let mut bez = BezPath::new();
        bez.move_to((0.0, 0.0));
        bez.curve_to((333.0, 1e-6), (666.0, 1e-6), (1000.0, 0.0));
        let sp: Vec<PathEl> = bez.elements().iter().copied().collect();
        assert!(fit_circle_or_arc_exact(&sp, &bez, false).is_none());
    }
}
