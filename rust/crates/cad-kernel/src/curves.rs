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
//!    - Closed or periodic flag: Periodic $C^2$ cubic spline
//!      solved via Sherman-Morrison cyclic tridiagonal algorithm.
//!    - Open curve without explicit tangents: **Natural** $C^2$ cubic spline ($M_0 = M_{n-1} = 0$),
//!      matching AutoCAD / BricsCAD / `ezdxf.math.fit_points_to_cad_cv` chord-length global
//!      cubic interpolation (e.g. `(0,0)-(50,40)-(100,0)` has exact arc length `131.536028`).

use acadrust::entities::Spline;
use acadrust::types::Vector3;

use kurbo::{
    CubicBez, Line, ParamCurve, ParamCurveArclen, ParamCurveExtrema, PathEl, PathSeg, Point,
    QuadBez, Shape,
};

const MAX_POINTS: usize = 131_072;
const MAX_DEGREE: usize = 16;
const MAX_DEPTH: usize = 24;
const MAX_WORK: usize = 16_000_000;

#[derive(Debug)]
pub struct SplinePart {
    pub points: Vec<Vector3>,
    pub length_xy: f64,
}

#[derive(Default, Debug)]
pub struct SplineTrace {
    pub parts: Vec<SplinePart>,
    pub max_depth: usize,
    pub point_count: usize,
    work: usize,
    controls: Option<SplineControls>,
    contour_tol: f64,
}

/// Projected Bézier controls in traversal order. Each entry is (x,y,z,w), with
/// weights normalized per span. Kept only during geometric revision checks.
pub type SplineControls = Vec<Vec<[f64; 4]>>;

type CurveResult<T> = Result<T, &'static str>;

fn finite(p: Vector3) -> bool {
    p.x.is_finite() && p.y.is_finite() && p.z.is_finite()
}

impl SplineTrace {
    fn append(&mut self, point: Vector3) -> CurveResult<()> {
        if self.point_count >= MAX_POINTS {
            return Err("spline_point_budget");
        }
        if !finite(point) {
            return Err("spline_nonfinite");
        }
        self.parts.last_mut().unwrap().points.push(point);
        self.point_count += 1;
        Ok(())
    }

    fn start(&mut self, point: Vector3) -> CurveResult<()> {
        self.parts.push(SplinePart {
            points: Vec::new(),
            length_xy: 0.0,
        });
        self.append(point)
    }

    // Include extrema explicitly so display tolerances cannot erase bounding coordinates.
    fn polynomial(&mut self, seg: PathSeg, z: f64, scale: f64) -> CurveResult<()> {
        let tol = (scale * 1e-4).max(self.contour_tol);
        self.parts.last_mut().unwrap().length_xy += seg.arclen(scale * 1e-10);
        for range in seg.extrema_ranges() {
            if range.start >= range.end {
                continue;
            }
            let mut result = Ok(());
            kurbo::flatten(seg.subsegment(range).path_elements(tol), tol, |el| {
                if let PathEl::LineTo(p) = el {
                    if result.is_ok() {
                        result = self.append(Vector3::new(p.x, p.y, z));
                    }
                }
            });
            result?;
        }
        Ok(())
    }

    fn spend(&mut self, cost: usize) -> CurveResult<()> {
        self.work += cost;
        if self.work > MAX_WORK {
            return Err("spline_work_budget");
        }
        Ok(())
    }

    // For positive rational weights the chord and control polygon bound length.
    // Keep the 3D coordinates even when the drawing plane projects to a point.
    fn rational(&mut self, controls: &[Weighted], depth: usize, allowance: f64) -> CurveResult<()> {
        self.max_depth = self.max_depth.max(depth);
        self.spend(controls.len().pow(2))?;
        let a = controls[0].0;
        let b = controls.last().unwrap().0;
        let polygon = controls
            .windows(2)
            .map(|w| (w[1].0 - w[0].0).length())
            .sum::<f64>();
        let polygon_xy = controls
            .windows(2)
            .map(|w| xy(w[1].0).distance(xy(w[0].0)))
            .sum::<f64>();
        let chord_xy = xy(a).distance(xy(b));
        // A local relative test alone cannot converge at a cusp or once
        // coordinates round to adjacent ULPs. Split the span's absolute
        // allowance along the recursion tree and account for roundoff.
        let allowance = if depth == 0 {
            polygon_xy * 1e-6
        } else {
            allowance
        };
        let ulp = f64::EPSILON
            * controls
                .iter()
                .map(|p| p.0.x.abs().max(p.0.y.abs()).max(p.0.z.abs()))
                .fold(0.0, f64::max)
            * controls.len() as f64;
        let limit = allowance.max(ulp);
        if polygon - (b - a).length() <= limit.max(polygon * 1e-6)
            && polygon_xy - chord_xy <= limit.max(polygon_xy * 1e-6)
        {
            self.parts.last_mut().unwrap().length_xy += (polygon_xy + chord_xy) * 0.5;
            return self.append(b);
        }
        if depth == MAX_DEPTH {
            return Err("spline_depth_budget");
        }
        let mut right = [Weighted::default(); MAX_DEGREE + 1];
        let mut left = right;
        let n = controls.len();
        right[..n].copy_from_slice(controls);
        for i in 0..n {
            left[i] = right[0];
            for j in 0..n - i - 1 {
                right[j] = right[j].blend(right[j + 1], 0.5)?;
            }
        }
        self.rational(&left[..n], depth + 1, allowance * 0.5)?;
        self.rational(&right[..n], depth + 1, allowance * 0.5)
    }

    fn bezier(&mut self, controls: &[Weighted], split: bool) -> CurveResult<()> {
        let first = controls[0];
        if let Some(parts) = self.controls.as_mut() {
            if split || parts.is_empty() {
                parts.push(Vec::new());
            }
            let scale = controls.iter().map(|p| p.1).fold(0.0, f64::max);
            parts
                .last_mut()
                .unwrap()
                .extend(controls.iter().map(|p| [p.0.x, p.0.y, p.0.z, p.1 / scale]));
            return Ok(());
        }
        if split || self.parts.is_empty() {
            self.start(first.0)?;
        }
        if controls.len() > 4
            || controls
                .iter()
                .any(|p| p.1 != first.1 || p.0.z != first.0.z)
        {
            return self.rational(controls, 0, 0.0);
        }
        let scale = controls
            .windows(2)
            .map(|w| xy(w[1].0).distance(xy(w[0].0)))
            .sum::<f64>();
        if !scale.is_finite() {
            return Err("spline_nonfinite");
        }
        if scale <= f64::MIN_POSITIVE {
            return self.append(controls.last().unwrap().0);
        }
        let seg = match controls {
            [a, b] => PathSeg::Line(Line::new(xy(a.0), xy(b.0))),
            [a, b, c] => PathSeg::Quad(QuadBez::new(xy(a.0), xy(b.0), xy(c.0))),
            [a, b, c, d] => PathSeg::Cubic(CubicBez::new(xy(a.0), xy(b.0), xy(c.0), xy(d.0))),
            _ => unreachable!(),
        };
        self.polynomial(seg, first.0.z, scale)
    }

    fn single(self) -> Vec<Vector3> {
        if self.parts.len() == 1 {
            self.parts.into_iter().next().unwrap().points
        } else {
            // A flat point list cannot represent pen-up moves.
            Vec::new()
        }
    }
}

fn xy(p: Vector3) -> Point {
    Point::new(p.x, p.y)
}

#[derive(Clone, Copy, Default)]
struct Weighted(Vector3, f64);

impl Weighted {
    fn blend(self, other: Self, t: f64) -> CurveResult<Self> {
        if t == 0.0 {
            return Ok(self);
        }
        if t == 1.0 {
            return Ok(other);
        }
        let w = if self.1 == other.1 {
            self.1
        } else {
            (1.0 - t) * self.1 + t * other.1
        };
        let fraction = t * other.1 / w;
        let p = self.0 + (other.0 - self.0) * fraction;
        if !finite(p) || !w.is_finite() || w <= 0.0 {
            return Err("spline_nonfinite");
        }
        Ok(Self(p, w))
    }
}

/// Apply placement before computing projected extrema and arc lengths.
pub fn trace_spline(sp: &Spline, map: impl Fn(Vector3) -> Vector3) -> CurveResult<SplineTrace> {
    trace_spline_into(sp, map, SplineTrace::default())
}

pub fn spline_controls(
    sp: &Spline,
    map: impl Fn(Vector3) -> Vector3,
) -> CurveResult<SplineControls> {
    let sink = SplineTrace {
        controls: Some(Vec::new()),
        ..Default::default()
    };
    Ok(trace_spline_into(sp, map, sink)?.controls.unwrap())
}

fn trace_spline_into(
    sp: &Spline,
    map: impl Fn(Vector3) -> Vector3,
    trace: SplineTrace,
) -> CurveResult<SplineTrace> {
    if sp.control_points.len().max(sp.fit_points.len()) > MAX_POINTS {
        return Err("spline_point_budget");
    }
    if !sp.control_points.is_empty() {
        if sp.weights.iter().all(|&w| w == 1.0) {
            if let Some((points, knots)) = sp.periodic_to_clamped_cubic() {
                return trace_knots(3, &knots, &points, &[], map, trace);
            }
        }
        return trace_knots(
            sp.degree,
            &sp.knots,
            &sp.control_points,
            &sp.weights,
            map,
            trace,
        );
    }
    trace_fit(
        &sp.fit_points,
        sp.flags.closed || sp.flags.periodic,
        nonzero_tangent(sp.begin_tangent),
        nonzero_tangent(sp.end_tangent),
        sp.knot_parameterization,
        map,
        trace,
    )
}

pub fn eval_spline_3d(sp: &Spline) -> Vec<Vector3> {
    trace_spline(sp, |p| p)
        .map(SplineTrace::single)
        .unwrap_or_default()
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
        se.control_points.iter().map(|p| p.z).collect()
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
    let trace = if !ctrl3.is_empty() {
        trace_knots(
            degree,
            knots,
            &ctrl3,
            weights,
            |p| p,
            SplineTrace::default(),
        )
    } else {
        let fits: Vec<_> = fit_points
            .iter()
            .map(|&(x, y)| Vector3::new(x, y, 0.0))
            .collect();
        trace_fit(&fits, closed, None, None, 0, |p| p, SplineTrace::default())
    };
    trace
        .map(SplineTrace::single)
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.x, p.y))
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

// The locked acadrust revision exposes flatten() but keeps nurbs_curve_parts
// private. Evaluate the de Boor blossom at the two ends of each nonempty span
// to obtain exact Bernstein coefficients, even at adjacent floating-point knots.
fn trace_knots(
    degree: i32,
    knots: &[f64],
    controls: &[Vector3],
    weights: &[f64],
    map: impl Fn(Vector3) -> Vector3,
    mut trace: SplineTrace,
) -> CurveResult<SplineTrace> {
    let n = controls.len();
    let d = degree as usize;
    if !(1..=MAX_DEGREE).contains(&d)
        || d >= n
        || n > MAX_POINTS
        || knots.len() != n + d + 1
        || knots.iter().any(|k| !k.is_finite())
        || knots.windows(2).any(|w| w[0] > w[1])
        || knots[d] >= knots[n]
        || knots.windows(d + 2).any(|w| w[0] == w[d + 1])
    {
        return Err("spline_invalid_knots");
    }
    if (!weights.is_empty() && weights.len() != n)
        || weights.iter().any(|w| !w.is_finite() || *w <= 0.0)
    {
        return Err("spline_invalid_weights");
    }
    let mut src = [Weighted::default(); MAX_DEGREE + 1];
    let mut bez = src;
    if n > 64 && trace.controls.is_none() {
        // Use a common world-space flattening tolerance for long control nets.
        // All span endpoints/extrema and the independent arclen are retained.
        let base = xy(map(controls[0]));
        let size = controls
            .iter()
            .map(|&p| base.distance(xy(map(p))))
            .fold(0.0, f64::max);
        trace.contour_tol = size * 1e-5;
    }
    for i in d..n {
        let (lo, hi) = (knots[i], knots[i + 1]);
        if lo == hi {
            continue;
        }
        trace.spend((d + 1).pow(3))?;
        for (j, dst) in src[..=d].iter_mut().enumerate() {
            let k = i - d + j;
            let p = map(controls[k]);
            if !finite(p) {
                return Err("spline_nonfinite");
            }
            *dst = Weighted(p, weights.get(k).copied().unwrap_or(1.0));
        }
        for (j, ctrl) in bez[..=d].iter_mut().enumerate() {
            let mut work = src;
            for r in 1..=d {
                let u = if r <= d - j { lo } else { hi };
                for k in (r..=d).rev() {
                    let a = knots[i - d + k];
                    let b = knots[i + k + 1 - r];
                    work[k] = work[k - 1].blend(work[k], (u - a) / (b - a))?;
                }
            }
            *ctrl = work[d];
        }
        trace.bezier(&bez[..=d], knots[i - d] == lo)?;
    }
    Ok(trace)
}

/// Chord-length parameterized $C^2$ cubic spline interpolation through `fit_points`.
fn trace_fit(
    raw_fit_points: &[Vector3],
    closed_flag: bool,
    start_tangent: Option<Vector3>,
    end_tangent: Option<Vector3>,
    parameterization: i32,
    map: impl Fn(Vector3) -> Vector3,
    mut trace: SplineTrace,
) -> CurveResult<SplineTrace> {
    if raw_fit_points.len() > MAX_POINTS || raw_fit_points.iter().any(|&p| !finite(p)) {
        return Err("spline_invalid_fit");
    }
    // Deduplicate consecutive identical points while preserving closure signal.
    let mut pts: Vec<Vector3> = Vec::with_capacity(raw_fit_points.len() + 1);
    pts.extend_from_slice(raw_fit_points);
    pts.dedup();
    if pts.len() < 2 {
        return Err("spline_invalid_fit");
    }
    let first = pts[0];
    let last = *pts.last().unwrap();
    let endpoints_coincident = first == last;
    let is_periodic =
        closed_flag && pts.len() >= 3 && start_tangent.is_none() && end_tangent.is_none();
    if is_periodic && !endpoints_coincident {
        pts.push(first);
    }

    let n = pts.len();
    if n == 2 {
        trace.bezier(&[first, last].map(|p| Weighted(map(p), 1.0)), true)?;
        return Ok(trace);
    }

    // Cumulative chord-length parameterization: t_0 = 0, h_i = ||P_{i+1} - P_i||.
    let mut h: Vec<f64> = Vec::with_capacity(n - 1);
    for i in 0..(n - 1) {
        let dx = pts[i + 1].x - pts[i].x;
        let dy = pts[i + 1].y - pts[i].y;
        let dz = pts[i + 1].z - pts[i].z;
        let chord = dx.hypot(dy).hypot(dz);
        h.push(match parameterization {
            0 => chord,
            1 => chord.sqrt(),
            2 => 1.0,
            _ => return Err("spline_custom_parameterization"),
        });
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

    for i in 0..n - 1 {
        let a = pts[i];
        let b = pts[i + 1];
        let m0 = Vector3::new(mx[i], my[i], mz[i]);
        let m1 = Vector3::new(mx[i + 1], my[i + 1], mz[i + 1]);
        let scale = h[i] * h[i] / 18.0;
        let c1 = a + (b - a) / 3.0 - (m0 * 2.0 + m1) * scale;
        let c2 = b + (a - b) / 3.0 - (m1 * 2.0 + m0) * scale;
        trace.bezier(&[a, c1, c2, b].map(|p| Weighted(map(p), 1.0)), false)?;
    }
    Ok(trace)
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
    fn narrow_and_reparameterized_spans_retain_extrema_and_length() {
        let mut sp = Spline::from_control_points(
            2,
            vec![
                Vector3::new(0., 0., 0.),
                Vector3::new(5., 0., 0.),
                Vector3::new(10., 0., 0.),
                Vector3::new(11., 100., 0.),
                Vector3::new(12., 0., 0.),
                Vector3::new(15., 0., 0.),
                Vector3::new(20., 0., 0.),
            ],
        );
        let mut prev = None;
        for (a, b) in [(0.501, 0.502), (0.5, 0.5f64.next_up()), (0.25, 0.75)] {
            sp.knots = vec![0., 0., 0., a, a, b, b, 1., 1., 1.];
            let trace = trace_spline(&sp, |p| p).unwrap();
            assert_eq!(trace.parts.len(), 1);
            let part = &trace.parts[0];
            assert!(
                (part.length_xy - (18.0 + 10001f64.sqrt() + 100f64.asinh() / 100.0)).abs() < 1e-8
            );
            assert!(part.points.iter().any(|p| p.y == 50.0));
            if let Some(old) = prev {
                assert_eq!(part.points, old);
            }
            prev = Some(part.points.clone());
        }
    }

    #[test]
    fn rational_quarter_circle_and_invalid_weights() {
        let mut sp = Spline::from_control_points(
            2,
            vec![
                Vector3::new(1., 0., 0.),
                Vector3::new(1., 1., 0.),
                Vector3::new(0., 1., 0.),
            ],
        );
        sp.weights = vec![1., 0.5f64.sqrt(), 1.];
        let trace = trace_spline(&sp, |p| p).unwrap();
        let part = &trace.parts[0];
        assert!((part.length_xy - std::f64::consts::FRAC_PI_2).abs() < 1e-6);
        assert!(part.points.iter().all(|p| (p.length() - 1.).abs() < 1e-12));
        assert!(trace.max_depth > 0 && trace.max_depth < MAX_DEPTH);
        assert!(trace.point_count < MAX_POINTS);
        sp.weights[1] = 0.;
        assert_eq!(
            trace_spline(&sp, |p| p).unwrap_err(),
            "spline_invalid_weights"
        );
        assert!(eval_spline_3d(&sp).is_empty());
    }

    #[test]
    fn discontinuous_knots_split_without_jump_and_fail_closed_on_damage() {
        let mut sp = Spline::from_control_points(
            1,
            vec![
                Vector3::new(0., 0., 0.),
                Vector3::new(1., 0., 0.),
                Vector3::new(90., 0., 0.),
                Vector3::new(92., 0., 0.),
            ],
        );
        sp.knots = vec![0., 0., 1., 1., 2., 2.];
        let trace = trace_spline(&sp, |p| p).unwrap();
        assert_eq!(trace.parts.len(), 2);
        assert_eq!(
            trace.parts.iter().map(|part| part.length_xy).sum::<f64>(),
            3.0
        );
        sp.knots[2] = 3.;
        assert_eq!(
            trace_spline(&sp, |p| p).unwrap_err(),
            "spline_invalid_knots"
        );
        sp.control_points.resize(MAX_POINTS + 1, Vector3::ZERO);
        assert_eq!(trace_spline(&sp, |p| p).unwrap_err(), "spline_point_budget");
    }

    #[test]
    fn periodic_dwg_and_fit_end_conditions() {
        let mut sp = Spline::from_control_points(
            3,
            vec![
                Vector3::new(0., 0., 0.),
                Vector3::new(1., 0., 0.),
                Vector3::new(1., 1., 0.),
                Vector3::new(0., 1., 0.),
            ],
        );
        sp.knots = vec![0., 1., 2., 3., 4.];
        sp.flags.periodic = true;
        let trace = trace_spline(&sp, |p| p).unwrap();
        let pts = &trace.parts[0].points;
        assert_eq!(pts.first(), pts.last());
        let mut fit = Spline::from_fit_points(sp.control_points);
        let plain = trace_spline(&fit, |p| p).unwrap();
        fit.begin_tangent = Vector3::new(0., 1., 0.);
        fit.end_tangent = Vector3::new(-1., 0., 0.);
        let clamped = trace_spline(&fit, |p| p).unwrap();
        assert_ne!(plain.parts[0].length_xy, clamped.parts[0].length_xy);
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
        assert!(
            pts.len() >= 32,
            "must emit smooth sampled curve, got {}",
            pts.len()
        );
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
        assert!(
            (max_y - 40.0).abs() < 1e-3,
            "peak y must be 40.0, got {max_y}"
        );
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
        assert!(
            len > 60.0 && len < 66.0,
            "expected smooth closed loop ~62.83, got {len}"
        );
    }
}
