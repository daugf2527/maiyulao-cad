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
    let is_rational = weights.len() == n_ctrl
        && weights
            .iter()
            .any(|&w| w.is_finite() && w > 1e-12 && (w - 1.0).abs() > 1e-12);
    let mut span = deg;

    if !is_rational {
        // Non-rational B-spline fast path (99%+ of CAD splines): skip homogeneous weight `w`
        // and 3 divisions per sample, advancing knot `span` monotonically in O(1) amortized.
        let mut d3 = vec![[0.0_f64; 3]; deg + 1];
        for step in 0..=steps {
            let u = if step == steps {
                k1
            } else {
                k0 + (k1 - k0) * (step as f64) / (steps as f64)
            };
            if step == steps {
                span = n_ctrl - 1;
                while span > deg && knots[span] >= k1 {
                    span -= 1;
                }
            } else {
                while span + 1 < n_ctrl && u >= knots[span + 1] {
                    span += 1;
                }
            }
            for j in 0..=deg {
                let cp = control_points[span - deg + j];
                d3[j] = [cp.x, cp.y, cp.z];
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
                    let om = 1.0 - alpha;
                    d3[j][0] = om * d3[j - 1][0] + alpha * d3[j][0];
                    d3[j][1] = om * d3[j - 1][1] + alpha * d3[j][1];
                    d3[j][2] = om * d3[j - 1][2] + alpha * d3[j][2];
                }
            }
            let pt = Vector3::new(d3[deg][0], d3[deg][1], d3[deg][2]);
            if pt.x.is_finite() && pt.y.is_finite() && pt.z.is_finite() {
                out.push(pt);
            }
        }
    } else {
        let mut d = vec![[0.0_f64; 4]; deg + 1];
        for step in 0..=steps {
            let u = if step == steps {
                k1
            } else {
                k0 + (k1 - k0) * (step as f64) / (steps as f64)
            };
            if step == steps {
                span = n_ctrl - 1;
                while span > deg && knots[span] >= k1 {
                    span -= 1;
                }
            } else {
                while span + 1 < n_ctrl && u >= knots[span + 1] {
                    span += 1;
                }
            }

            for j in 0..=deg {
                let idx = span - deg + j;
                let cp = control_points[idx];
                let w = if weights[idx].is_finite() && weights[idx] > 1e-12 {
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
                    let om = 1.0 - alpha;
                    d[j][0] = om * d[j - 1][0] + alpha * d[j][0];
                    d[j][1] = om * d[j - 1][1] + alpha * d[j][1];
                    d[j][2] = om * d[j - 1][2] + alpha * d[j][2];
                    d[j][3] = om * d[j - 1][3] + alpha * d[j][3];
                }
            }
            let w_sum = d[deg][3];
            if w_sum.abs() > 1e-12 {
                let inv_w = 1.0 / w_sum;
                let pt = Vector3::new(d[deg][0] * inv_w, d[deg][1] * inv_w, d[deg][2] * inv_w);
                if pt.x.is_finite() && pt.y.is_finite() && pt.z.is_finite() {
                    out.push(pt);
                }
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
        solve_periodic_second_derivs_3d(&h, &xs, &ys, &zs)
    } else {
        // AutoCAD / BricsCAD standard fit-point cubic spline: chord-length Natural C² (M_0 = M_{n-1} = 0),
        // or Clamped when explicit non-zero start/end tangents are supplied.
        // Factorize the shared tridiagonal `(h)` matrix ONCE for all 3 coordinates!
        solve_clamped_or_natural_second_derivs_3d(&h, &xs, &ys, &zs, start_tangent, end_tangent)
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

/// Factorize a tridiagonal matrix `(a, b, c)` ONCE via Thomas LU (`cp`, `inv_denom`) and solve
/// multiple RHS vectors in O(n) each with zero redundant divisions.
struct ThomasFactor {
    a: Vec<f64>,
    cp: Vec<f64>,
    inv_denom: Vec<f64>,
}

impl ThomasFactor {
    fn new(a: &[f64], b: &[f64], c: &[f64]) -> Self {
        let n = b.len();
        let mut cp = vec![0.0; n];
        let mut inv_denom = vec![0.0; n];
        if n > 0 {
            let denom0 = if b[0].abs() > 1e-15 { b[0] } else { 1e-15 };
            inv_denom[0] = 1.0 / denom0;
            cp[0] = c[0] * inv_denom[0];
            for i in 1..n {
                let mut denom = b[i] - a[i] * cp[i - 1];
                if denom.abs() <= 1e-15 {
                    denom = if denom >= 0.0 { 1e-15 } else { -1e-15 };
                }
                inv_denom[i] = 1.0 / denom;
                cp[i] = c[i] * inv_denom[i];
            }
        }
        Self {
            a: a.to_vec(),
            cp,
            inv_denom,
        }
    }

    fn solve(&self, d: &[f64]) -> Vec<f64> {
        let n = self.cp.len();
        if n == 0 {
            return Vec::new();
        }
        let mut x = vec![0.0; n];
        x[0] = d[0] * self.inv_denom[0];
        for i in 1..n {
            x[i] = (d[i] - self.a[i] * x[i - 1]) * self.inv_denom[i];
        }
        for i in (0..(n - 1)).rev() {
            x[i] -= self.cp[i] * x[i + 1];
        }
        x
    }
}

/// Solve Natural/Clamped $C^2$ cubic spline second derivatives for `(X, Y, Z)` simultaneously
/// using a single shared Thomas LU factorization.
fn solve_clamped_or_natural_second_derivs_3d(
    h: &[f64],
    xs: &[f64],
    ys: &[f64],
    zs: &[f64],
    start_t: Option<Vector3>,
    end_t: Option<Vector3>,
) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let n = xs.len();
    if n < 3 {
        return (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
    }
    let mut a = vec![0.0; n];
    let mut b = vec![0.0; n];
    let mut c = vec![0.0; n];
    let mut rx = vec![0.0; n];
    let mut ry = vec![0.0; n];
    let mut rz = vec![0.0; n];

    if let Some(t0) = start_t {
        b[0] = 2.0 * h[0];
        c[0] = h[0];
        let inv_h0 = 1.0 / h[0];
        rx[0] = 6.0 * ((xs[1] - xs[0]) * inv_h0 - t0.x);
        ry[0] = 6.0 * ((ys[1] - ys[0]) * inv_h0 - t0.y);
        rz[0] = 6.0 * ((zs[1] - zs[0]) * inv_h0 - t0.z);
    } else {
        b[0] = 1.0;
    }

    for i in 1..(n - 1) {
        let hm = h[i - 1];
        let hi = h[i];
        let inv_hm = 1.0 / hm;
        let inv_hi = 1.0 / hi;
        a[i] = hm;
        b[i] = 2.0 * (hm + hi);
        c[i] = hi;
        rx[i] = 6.0 * ((xs[i + 1] - xs[i]) * inv_hi - (xs[i] - xs[i - 1]) * inv_hm);
        ry[i] = 6.0 * ((ys[i + 1] - ys[i]) * inv_hi - (ys[i] - ys[i - 1]) * inv_hm);
        rz[i] = 6.0 * ((zs[i + 1] - zs[i]) * inv_hi - (zs[i] - zs[i - 1]) * inv_hm);
    }

    if let Some(tn) = end_t {
        let hl = h[n - 2];
        let inv_hl = 1.0 / hl;
        a[n - 1] = hl;
        b[n - 1] = 2.0 * hl;
        rx[n - 1] = 6.0 * (tn.x - (xs[n - 1] - xs[n - 2]) * inv_hl);
        ry[n - 1] = 6.0 * (tn.y - (ys[n - 1] - ys[n - 2]) * inv_hl);
        rz[n - 1] = 6.0 * (tn.z - (zs[n - 1] - zs[n - 2]) * inv_hl);
    } else {
        b[n - 1] = 1.0;
    }

    let fac = ThomasFactor::new(&a, &b, &c);
    (fac.solve(&rx), fac.solve(&ry), fac.solve(&rz))
}

/// Solve Periodic $C^2$ cubic spline for `(X, Y, Z)` simultaneously via Sherman-Morrison
/// using a single shared Thomas LU factorization & shared `z_sol`.
fn solve_periodic_second_derivs_3d(
    h: &[f64],
    xs: &[f64],
    ys: &[f64],
    zs: &[f64],
) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let n = xs.len();
    let m = n - 1;
    if m < 3 {
        return (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
    }
    let mut a = vec![0.0; m];
    let mut b = vec![0.0; m];
    let mut c = vec![0.0; m];
    let mut rx = vec![0.0; m];
    let mut ry = vec![0.0; m];
    let mut rz = vec![0.0; m];
    for i in 0..m {
        let prev = if i == 0 { m - 1 } else { i - 1 };
        let next = (i + 1) % m;
        let hp = h[prev];
        let hi = h[i];
        let inv_hp = 1.0 / hp;
        let inv_hi = 1.0 / hi;
        a[i] = hp;
        b[i] = 2.0 * (hp + hi);
        c[i] = hi;
        rx[i] = 6.0 * ((xs[next] - xs[i]) * inv_hi - (xs[i] - xs[prev]) * inv_hp);
        ry[i] = 6.0 * ((ys[next] - ys[i]) * inv_hi - (ys[i] - ys[prev]) * inv_hp);
        rz[i] = 6.0 * ((zs[next] - zs[i]) * inv_hi - (zs[i] - zs[prev]) * inv_hp);
    }

    let alpha = c[m - 1];
    let beta = a[0];
    let gamma = -b[0];
    if gamma.abs() < 1e-12 {
        return (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
    }
    let mut b_mod = b;
    b_mod[0] -= gamma;
    b_mod[m - 1] -= alpha * beta / gamma;
    a[0] = 0.0;
    c[m - 1] = 0.0;

    let fac = ThomasFactor::new(&a, &b_mod, &c);
    let mut u = vec![0.0; m];
    u[0] = gamma;
    u[m - 1] = alpha;
    let z_sol = fac.solve(&u);
    let v_dot_z = z_sol[0] + (beta / gamma) * z_sol[m - 1];
    let inv_denom = if (1.0 + v_dot_z).abs() > 1e-12 {
        1.0 / (1.0 + v_dot_z)
    } else {
        0.0
    };

    let finish = |rhs: &[f64]| -> Vec<f64> {
        let x_sol = fac.solve(rhs);
        let v_dot_x = x_sol[0] + (beta / gamma) * x_sol[m - 1];
        let factor = v_dot_x * inv_denom;
        let mut out = vec![0.0; n];
        for i in 0..m {
            out[i] = x_sol[i] - factor * z_sol[i];
        }
        out[m] = out[0];
        out
    };
    (finish(&rx), finish(&ry), finish(&rz))
}

/// Append tessellated 2D arc vertices from `p0` to `p1` with DXF `bulge = tan(theta / 4)`.
pub fn append_bulge_arc_pts(pts: &mut Vec<[f64; 2]>, p0: [f64; 2], p1: [f64; 2], bulge: f64) {
    if bulge.abs() < 1e-6 || !bulge.is_finite() {
        pts.push(p1);
        return;
    }
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let chord2 = dx * dx + dy * dy;
    if chord2 < 1e-18 {
        pts.push(p1);
        return;
    }
    let b2 = bulge * bulge;
    // Universal-tangent identity: `cot(theta/2) = (1 - b^2) / (2 b)`.
    let half_cot = (1.0 - b2) / (4.0 * bulge);
    let cx = 0.5 * (p0[0] + p1[0]) - half_cot * dy;
    let cy = 0.5 * (p0[1] + p1[1]) + half_cot * dx;
    let theta = 4.0 * bulge.atan();
    let steps = ((theta.abs() / (std::f64::consts::PI / 18.0)).ceil() as usize).clamp(4, 36);
    let (sd, cd) = (theta / (steps as f64)).sin_cos();
    let mut rx = p0[0] - cx;
    let mut ry = p0[1] - cy;
    for _ in 1..steps {
        let nx = rx * cd - ry * sd;
        let ny = rx * sd + ry * cd;
        rx = nx;
        ry = ny;
        pts.push([cx + rx, cy + ry]);
    }
    pts.push(p1);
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
