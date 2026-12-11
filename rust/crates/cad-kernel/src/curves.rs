//! Unified parametric curve evaluation (NURBS + chord-length C² cubic fit-point splines).
//!
//! Replaces the 4 divergent spline samplers previously duplicated across `lib.rs`,
//! `scene_ir.rs`, `rich_ir/raster_vpclip.rs`, and `rich_ir/explode_bridge.rs`.
//!
//! # Mathematical Specification
//! 1. **NURBS / B-spline (`control_points` + `knots`)**:
//!    Exact Cox-de Boor de Boor recurrence in homogeneous coordinates `(w*x, w*y, w*z, w)`.
//! 2. **Fit-point-only spline (`fit_points`, no `control_points`)**:
//!    Chord-length parameterized $C^2$ cubic spline interpolation matching AutoCAD / SciPy:
//!    - 2 points: straight segment.
//!    - Explicit non-zero `start_tangent` / `end_tangent`: Clamped $C^2$ cubic spline.
//!    - Closed curve (matching endpoints or `flags.is_closed()`): Periodic $C^2$ cubic spline
//!      solved via Sherman-Morrison cyclic tridiagonal algorithm.
//!    - Open curve without explicit tangents: **Natural** $C^2$ cubic spline ($M_0 = M_{n-1} = 0$),
//!      matching AutoCAD / BricsCAD / `ezdxf.math.fit_points_to_cad_cv` chord-length global
//!      cubic interpolation (e.g. `(0,0)-(50,40)-(100,0)` has exact arc length `131.536028`).

use acadrust::entities::Spline;
use acadrust::types::Vector3;

/// Evaluate a DXF/DWG `SPLINE` entity into an ordered 3D polyline.
pub fn eval_spline_3d(sp: &Spline) -> Vec<Vector3> {
    let n_ctrl = sp.control_points.len();
    let deg = (sp.degree.max(1) as usize).min(n_ctrl.saturating_sub(1));
    if n_ctrl >= 2 && deg >= 1 && sp.knots.len() >= n_ctrl + deg + 1 {
        if let Some(pts) = eval_nurbs_3d_checked(
            deg,
            &sp.knots,
            &sp.control_points,
            &sp.weights,
        ) {
            return pts;
        }
    }
    if sp.fit_points.len() >= 2 {
        let start_tan = nonzero_tangent(sp.begin_tangent);
        let end_tan = nonzero_tangent(sp.end_tangent);
        let closed = sp.flags.closed || sp.flags.periodic;
        return eval_cubic_fit_spline_3d(&sp.fit_points, closed, start_tan, end_tan);
    }
    if !sp.control_points.is_empty() {
        return sp
            .control_points
            .iter()
            .copied()
            .filter(|p| p.x.is_finite() && p.y.is_finite() && p.z.is_finite())
            .collect();
    }
    Vec::new()
}

/// Evaluate a DXF/DWG `SPLINE` entity into 2D `(x, y)` points.
pub fn eval_spline_2d(sp: &Spline) -> Vec<(f64, f64)> {
    eval_spline_3d(sp).into_iter().map(|p| (p.x, p.y)).collect()
}

/// Evaluate a DXF/DWG `SPLINE` entity into 2D `[x, y]` points.
pub fn eval_spline_2d_arr(sp: &Spline) -> Vec<[f64; 2]> {
    eval_spline_3d(sp).into_iter().map(|p| [p.x, p.y]).collect()
}

/// Evaluate a 2D NURBS / fit-point spline from a Hatch `BoundaryEdge::Spline`.
pub fn eval_hatch_spline_edge_2d(se: &acadrust::entities::hatch::SplineEdge) -> Vec<(f64, f64)> {
    let ctrl: Vec<(f64, f64)> = se.control_points.iter().map(|p| (p.x, p.y)).collect();
    let weights: Vec<f64> = if se.rational {
        se.control_points
            .iter()
            .map(|p| if p.z.is_finite() && p.z > 1e-12 { p.z } else { 1.0 })
            .collect()
    } else {
        Vec::new()
    };
    let fits: Vec<(f64, f64)> = se.fit_points.iter().map(|p| (p.x, p.y)).collect();
    eval_nurbs_2d_raw(se.degree, &se.knots, &ctrl, &weights, &fits, se.periodic)
}

/// Evaluate a 2D NURBS / fit-point spline given raw Hatch `BoundaryEdge::Spline` arrays.
pub fn eval_nurbs_2d_raw(
    degree: i32,
    knots: &[f64],
    control_points: &[(f64, f64)],
    weights: &[f64],
    fit_points: &[(f64, f64)],
    closed: bool,
) -> Vec<(f64, f64)> {
    let ctrl3: Vec<Vector3> = control_points
        .iter()
        .map(|&(x, y)| Vector3::new(x, y, 0.0))
        .collect();
    let n_ctrl = ctrl3.len();
    let deg = (degree.max(1) as usize).min(n_ctrl.saturating_sub(1));
    if n_ctrl >= 2 && deg >= 1 && knots.len() >= n_ctrl + deg + 1 {
        if let Some(pts) = eval_nurbs_3d_checked(deg, knots, &ctrl3, weights) {
            return pts.into_iter().map(|p| (p.x, p.y)).collect();
        }
    }
    if fit_points.len() >= 2 {
        let fp3: Vec<Vector3> = fit_points
            .iter()
            .map(|&(x, y)| Vector3::new(x, y, 0.0))
            .collect();
        return eval_cubic_fit_spline_3d(&fp3, closed, None, None)
            .into_iter()
            .map(|p| (p.x, p.y))
            .collect();
    }
    control_points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect()
}

#[inline]
fn nonzero_tangent(v: Vector3) -> Option<Vector3> {
    if !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite() {
        return None;
    }
    let norm = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    if norm > 1e-9 {
        Some(Vector3::new(v.x / norm, v.y / norm, v.z / norm))
    } else {
        None
    }
}

/// Exact rational B-spline evaluation via de Boor's algorithm in homogeneous 4D coordinates.
fn eval_nurbs_3d_checked(
    deg: usize,
    knots: &[f64],
    control_points: &[Vector3],
    weights: &[f64],
) -> Option<Vec<Vector3>> {
    let n_ctrl = control_points.len();
    if n_ctrl < 2 || deg == 0 || deg >= n_ctrl || knots.len() < n_ctrl + deg + 1 {
        return None;
    }
    let k0 = knots[deg];
    let k1 = knots[n_ctrl];
    if !k0.is_finite() || !k1.is_finite() || (k1 - k0).abs() <= 1e-12 {
        return None;
    }

    let steps = (n_ctrl * 8).clamp(32, 4096);
    let mut out = Vec::with_capacity(steps + 1);
    let has_w = weights.len() == n_ctrl;
    let mut d = vec![[0.0_f64; 4]; deg + 1];

    for step in 0..=steps {
        let mut u = k0 + (k1 - k0) * (step as f64) / (steps as f64);
        if step == steps {
            u = k1;
        }
        let mut span = deg;
        if step == steps {
            // Find the last non-degenerate span ending at k1
            span = n_ctrl - 1;
            while span > deg && knots[span] >= k1 {
                span -= 1;
            }
        } else {
            for i in deg..n_ctrl {
                if u >= knots[i] && u < knots[i + 1] {
                    span = i;
                    break;
                }
            }
        }

        for j in 0..=deg {
            let idx = span - deg + j;
            let cp = control_points[idx];
            let w = if has_w && weights[idx].is_finite() && weights[idx] > 1e-12 {
                weights[idx]
            } else {
                1.0
            };
            d[j] = [cp.x * w, cp.y * w, cp.z * w, w];
        }
        for r in 1..=deg {
            for j in (r..=deg).rev() {
                let i_k = span - deg + j;
                let denom = knots[i_k + 1 + deg - r] - knots[i_k];
                let alpha = if denom.abs() > 1e-12 {
                    (u - knots[i_k]) / denom
                } else {
                    0.0
                };
                d[j][0] = (1.0 - alpha) * d[j - 1][0] + alpha * d[j][0];
                d[j][1] = (1.0 - alpha) * d[j - 1][1] + alpha * d[j][1];
                d[j][2] = (1.0 - alpha) * d[j - 1][2] + alpha * d[j][2];
                d[j][3] = (1.0 - alpha) * d[j - 1][3] + alpha * d[j][3];
            }
        }
        let w_sum = d[deg][3];
        if w_sum.abs() > 1e-12 {
            let pt = Vector3::new(
                d[deg][0] / w_sum,
                d[deg][1] / w_sum,
                d[deg][2] / w_sum,
            );
            if pt.x.is_finite() && pt.y.is_finite() && pt.z.is_finite() {
                out.push(pt);
            }
        }
    }
    (out.len() >= 2).then_some(out)
}

/// Chord-length parameterized $C^2$ cubic spline interpolation through `fit_points`.
fn eval_cubic_fit_spline_3d(
    raw_fit_points: &[Vector3],
    closed_flag: bool,
    start_tangent: Option<Vector3>,
    end_tangent: Option<Vector3>,
) -> Vec<Vector3> {
    // Deduplicate consecutive identical points while preserving closure signal.
    let mut pts: Vec<Vector3> = Vec::with_capacity(raw_fit_points.len() + 1);
    for &p in raw_fit_points {
        if !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite() {
            continue;
        }
        if let Some(&prev) = pts.last() {
            let d = ((p.x - prev.x).powi(2) + (p.y - prev.y).powi(2) + (p.z - prev.z).powi(2)).sqrt();
            if d <= 1e-12 {
                continue;
            }
        }
        pts.push(p);
    }
    if pts.len() < 2 {
        return pts;
    }
    let first = pts[0];
    let last = *pts.last().unwrap();
    let endpoints_coincident =
        ((first.x - last.x).powi(2) + (first.y - last.y).powi(2) + (first.z - last.z).powi(2)).sqrt()
            <= 1e-9;
    let is_periodic = (closed_flag || endpoints_coincident) && pts.len() >= 3 && start_tangent.is_none() && end_tangent.is_none();
    if is_periodic && !endpoints_coincident {
        pts.push(first);
    }

    let n = pts.len();
    if n == 2 {
        return pts;
    }

    // Cumulative chord-length parameterization: t_0 = 0, h_i = ||P_{i+1} - P_i||.
    let mut h: Vec<f64> = Vec::with_capacity(n - 1);
    for i in 0..(n - 1) {
        let dx = pts[i + 1].x - pts[i].x;
        let dy = pts[i + 1].y - pts[i].y;
        let dz = pts[i + 1].z - pts[i].z;
        h.push((dx * dx + dy * dy + dz * dz).sqrt().max(1e-12));
    }

    let xs: Vec<f64> = pts.iter().map(|p| p.x).collect();
    let ys: Vec<f64> = pts.iter().map(|p| p.y).collect();
    let zs: Vec<f64> = pts.iter().map(|p| p.z).collect();

    let (mx, my, mz) = if is_periodic && n >= 4 {
        (
            solve_periodic_second_derivs(&h, &xs),
            solve_periodic_second_derivs(&h, &ys),
            solve_periodic_second_derivs(&h, &zs),
        )
    } else {
        // AutoCAD / BricsCAD standard fit-point cubic spline: chord-length Natural C² (M_0 = M_{n-1} = 0),
        // or Clamped when explicit non-zero start/end tangents are supplied.
        let sx = start_tangent.map(|t| t.x);
        let sy = start_tangent.map(|t| t.y);
        let sz = start_tangent.map(|t| t.z);
        let ex = end_tangent.map(|t| t.x);
        let ey = end_tangent.map(|t| t.y);
        let ez = end_tangent.map(|t| t.z);
        (
            solve_clamped_or_natural_second_derivs(&h, &xs, sx, ex),
            solve_clamped_or_natural_second_derivs(&h, &ys, sy, ey),
            solve_clamped_or_natural_second_derivs(&h, &zs, sz, ez),
        )
    };

    // Sample each cubic Hermite-M segment smoothly (more subdivisions for fewer spans to ensure high accuracy).
    let segs = n - 1;
    let sub_per_seg = (96 / segs.max(1)).clamp(8, 48);
    let mut out = Vec::with_capacity(segs * sub_per_seg + 1);
    for i in 0..segs {
        let hi = h[i];
        let x0 = xs[i];
        let x1 = xs[i + 1];
        let y0 = ys[i];
        let y1 = ys[i + 1];
        let z0 = zs[i];
        let z1 = zs[i + 1];
        let mx0 = mx[i];
        let mx1 = mx[i + 1];
        let my0 = my[i];
        let my1 = my[i + 1];
        let mz0 = mz[i];
        let mz1 = mz[i + 1];
        let start_s = if i == 0 { 0 } else { 1 };
        for s in start_s..=sub_per_seg {
            let u = (s as f64) / (sub_per_seg as f64);
            let a = 1.0 - u;
            let b = u;
            let c = (a * a * a - a) * (hi * hi) / 6.0;
            let d = (b * b * b - b) * (hi * hi) / 6.0;
            out.push(Vector3::new(
                a * x0 + b * x1 + c * mx0 + d * mx1,
                a * y0 + b * y1 + c * my0 + d * my1,
                a * z0 + b * z1 + c * mz0 + d * mz1,
            ));
        }
    }
    out
}

/// Solve Clamped (where tangent is provided) or Natural ($M = 0$) $C^2$ cubic spline.
fn solve_clamped_or_natural_second_derivs(
    h: &[f64],
    y: &[f64],
    dy0: Option<f64>,
    dyn_: Option<f64>,
) -> Vec<f64> {
    let n = y.len();
    let mut a = vec![0.0; n];
    let mut b = vec![0.0; n];
    let mut c = vec![0.0; n];
    let mut rhs = vec![0.0; n];

    if let Some(t0) = dy0 {
        b[0] = 2.0 * h[0];
        c[0] = h[0];
        rhs[0] = 6.0 * ((y[1] - y[0]) / h[0] - t0);
    } else {
        b[0] = 1.0;
    }

    for i in 1..(n - 1) {
        a[i] = h[i - 1];
        b[i] = 2.0 * (h[i - 1] + h[i]);
        c[i] = h[i];
        rhs[i] = 6.0 * ((y[i + 1] - y[i]) / h[i] - (y[i] - y[i - 1]) / h[i - 1]);
    }

    if let Some(tn) = dyn_ {
        a[n - 1] = h[n - 2];
        b[n - 1] = 2.0 * h[n - 2];
        rhs[n - 1] = 6.0 * (tn - (y[n - 1] - y[n - 2]) / h[n - 2]);
    } else {
        b[n - 1] = 1.0;
    }

    thomas_solve(&a, &b, &c, &rhs)
}

/// Solve Periodic $C^2$ cubic spline ($y[n-1] == y[0]$, $M[n-1] == M[0]$) via Sherman-Morrison.
fn solve_periodic_second_derivs(h: &[f64], y: &[f64]) -> Vec<f64> {
    let n = y.len();
    let m = n - 1; // unknowns M[0..m], with M[m] = M[0]
    if m < 3 {
        return vec![0.0; n];
    }
    let mut a = vec![0.0; m];
    let mut b = vec![0.0; m];
    let mut c = vec![0.0; m];
    let mut rhs = vec![0.0; m];
    for i in 0..m {
        let prev = if i == 0 { m - 1 } else { i - 1 };
        let next = (i + 1) % m;
        a[i] = h[prev];
        b[i] = 2.0 * (h[prev] + h[i]);
        c[i] = h[i];
        rhs[i] = 6.0 * ((y[next] - y[i]) / h[i] - (y[i] - y[prev]) / h[prev]);
    }

    // Cyclic corners: alpha = c[m-1] (top-right / bottom-left coupling), beta = a[0]
    let alpha = c[m - 1];
    let beta = a[0];
    let gamma = -b[0];
    if gamma.abs() < 1e-12 {
        return vec![0.0; n];
    }
    let mut b_mod = b.clone();
    b_mod[0] -= gamma;
    b_mod[m - 1] -= alpha * beta / gamma;
    a[0] = 0.0;
    c[m - 1] = 0.0;

    let x_sol = thomas_solve(&a, &b_mod, &c, &rhs);
    let mut u = vec![0.0; m];
    u[0] = gamma;
    u[m - 1] = alpha;
    let z_sol = thomas_solve(&a, &b_mod, &c, &u);

    let v_dot_x = x_sol[0] + (beta / gamma) * x_sol[m - 1];
    let v_dot_z = z_sol[0] + (beta / gamma) * z_sol[m - 1];
    let factor = if (1.0 + v_dot_z).abs() > 1e-12 {
        v_dot_x / (1.0 + v_dot_z)
    } else {
        0.0
    };

    let mut out = vec![0.0; n];
    for i in 0..m {
        out[i] = x_sol[i] - factor * z_sol[i];
    }
    out[m] = out[0];
    out
}

/// Standard $O(n)$ Thomas tridiagonal linear solver (`a[i]*x[i-1] + b[i]*x[i] + c[i]*x[i+1] = d[i]`).
fn thomas_solve(a: &[f64], b: &[f64], c: &[f64], d: &[f64]) -> Vec<f64> {
    let n = b.len();
    if n == 0 {
        return Vec::new();
    }
    let mut cp = vec![0.0; n];
    let mut dp = vec![0.0; n];
    let denom0 = if b[0].abs() > 1e-15 { b[0] } else { 1e-15 };
    cp[0] = c[0] / denom0;
    dp[0] = d[0] / denom0;
    for i in 1..n {
        let mut denom = b[i] - a[i] * cp[i - 1];
        if denom.abs() <= 1e-15 {
            denom = if denom >= 0.0 { 1e-15 } else { -1e-15 };
        }
        cp[i] = c[i] / denom;
        dp[i] = (d[i] - a[i] * dp[i - 1]) / denom;
    }
    let mut x = vec![0.0; n];
    x[n - 1] = dp[n - 1];
    for i in (0..(n - 1)).rev() {
        x[i] = dp[i] - cp[i] * x[i + 1];
    }
    x
}

/// Append tessellated 2D arc vertices from `p0` to `p1` with DXF `bulge = tan(theta / 4)`.
pub fn append_bulge_arc_pts(pts: &mut Vec<[f64; 2]>, p0: [f64; 2], p1: [f64; 2], bulge: f64) {
    if bulge.abs() < 1e-6 || !bulge.is_finite() {
        pts.push(p1);
        return;
    }
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let chord = dx.hypot(dy);
    if chord < 1e-9 {
        pts.push(p1);
        return;
    }
    let theta = 4.0 * bulge.atan();
    let half = 0.5 * theta;
    let sin_h = half.sin();
    if sin_h.abs() < 1e-9 {
        pts.push(p1);
        return;
    }
    let r = (chord / (2.0 * sin_h)).abs();
    let d_perp = r * half.cos() * if bulge >= 0.0 { 1.0 } else { -1.0 };
    let mx = 0.5 * (p0[0] + p1[0]);
    let my = 0.5 * (p0[1] + p1[1]);
    let nx = -dy / chord;
    let ny = dx / chord;
    let cx = mx + nx * d_perp;
    let cy = my + ny * d_perp;
    let a0 = (p0[1] - cy).atan2(p0[0] - cx);
    let steps = ((theta.abs() / (std::f64::consts::PI / 18.0)).ceil() as usize).clamp(4, 36);
    for s in 1..=steps {
        let a = a0 + theta * (s as f64) / (steps as f64);
        pts.push([cx + r * a.cos(), cy + r * a.sin()]);
    }
}

/// Tessellate an OCS polyline with DXF `bulge` arcs and map to 2D WCS via AutoCAD Arbitrary Axis Algorithm.
pub fn tessellate_ocs_bulge_poly(
    verts: &[([f64; 2], f64)],
    closed: bool,
    elevation: f64,
    normal: Vector3,
) -> Vec<[f64; 2]> {
    let n = verts.len();
    if n < 2 {
        return Vec::new();
    }
    let to_wcs = if normal.length_squared() > 1e-20 {
        acadrust::types::Matrix3::arbitrary_axis(normal)
    } else {
        acadrust::types::Matrix3::identity()
    };

    let mut ocs_pts = Vec::with_capacity(n + 16);
    ocs_pts.push(verts[0].0);
    let segs = if closed { n } else { n - 1 };
    for i in 0..segs {
        let (p0, b0) = verts[i];
        let (p1, _) = verts[(i + 1) % n];
        append_bulge_arc_pts(&mut ocs_pts, p0, p1, b0);
    }

    if closed && ocs_pts.len() > 2 {
        if let (Some(first), Some(last)) = (ocs_pts.first().copied(), ocs_pts.last().copied()) {
            if (first[0] - last[0]).hypot(first[1] - last[1]) < 1e-9 {
                ocs_pts.pop();
            }
        }
    }

    ocs_pts
        .into_iter()
        .filter_map(|[x, y]| {
            let p = to_wcs * Vector3::new(x, y, elevation);
            (p.x.is_finite() && p.y.is_finite()).then_some([p.x, p.y])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn polyline_len_3d(pts: &[Vector3]) -> f64 {
        pts.windows(2)
            .map(|w| {
                let dx = w[1].x - w[0].x;
                let dy = w[1].y - w[0].y;
                let dz = w[1].z - w[0].z;
                (dx * dx + dy * dy + dz * dz).sqrt()
            })
            .sum()
    }

    #[test]
    fn test_v6_10_fit_point_only_cubic_spline_arc_length() {
        let mut sp = Spline::new();
        sp.degree = 3;
        sp.fit_points = vec![
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(50.0, 40.0, 0.0),
            Vector3::new(100.0, 0.0, 0.0),
        ];
        let pts = eval_spline_3d(&sp);
        assert!(pts.len() >= 32, "must emit smooth sampled curve, got {}", pts.len());
        let len = polyline_len_3d(&pts);
        // Exact AutoCAD Natural C² cubic spline (`ezdxf.math.fit_points_to_cad_cv`) through
        // (0,0)-(50,40)-(100,0): y(u) = 40*(1.5u - 0.5u^3), exact arc length = 131.536028
        // (strictly greater than straight chord 128.062485).
        assert!(
            (len - 131.536028).abs() < 0.05,
            "expected AutoCAD natural C2 spline length ~131.5360, got {len:.6}"
        );
        // Must interpolate all fit points
        assert!((pts.first().unwrap().x - 0.0).abs() < 1e-9);
        assert!((pts.last().unwrap().x - 100.0).abs() < 1e-9);
        let max_y = pts.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
        assert!((max_y - 40.0).abs() < 1e-3, "peak y must be 40.0, got {max_y}");
    }

    #[test]
    fn test_fit_point_spline_four_points_and_periodic_closure() {
        let mut sp = Spline::new();
        sp.degree = 3;
        sp.fit_points = vec![
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(10.0, 10.0, 0.0),
            Vector3::new(20.0, 0.0, 0.0),
            Vector3::new(10.0, -10.0, 0.0),
        ];
        sp.flags.closed = true;
        let pts = eval_spline_3d(&sp);
        assert!(pts.len() >= 32);
        let d_close = (pts.first().unwrap().x - pts.last().unwrap().x)
            .hypot(pts.first().unwrap().y - pts.last().unwrap().y);
        assert!(d_close < 1e-9, "periodic spline must close cleanly");
        // Smooth closed loop through diamond corners approximates a circle of radius 10 (perimeter ~62.83)
        let len = polyline_len_3d(&pts);
        assert!(len > 60.0 && len < 66.0, "expected smooth closed loop ~62.83, got {len}");
    }
}
