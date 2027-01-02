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

pub mod biarc;
pub mod bulge;
pub mod policy;
pub mod shallow;

pub use bulge::{
    append_bulge_arc_pts, append_bulge_arc_pts_policy, bulge_arc, bulge_poly_bbox_xy,
    display_arc_steps, drawable_bulge_arc, emit_bulge_arc_interior, placed_bulge_arc,
    project_bulge_poly, tessellate_ocs_bulge_poly, viewport_bulge_poly, visit_bulge_poly,
    visit_bulge_segment, visit_placed_bulge_poly, visit_placed_bulge_poly_policy,
};
pub use policy::ArcStepPolicy;

mod crossings;
mod branches;
pub use branches::CommonProjection;
mod graph;
pub use graph::SplineContact;
mod prepared;
pub use prepared::SplinePlans;
mod sections;
pub use sections::SplineSection;
pub use crossings::{ArcCrossing, ArcLens};

use kurbo::{
    CubicBez, Line, ParamCurve, ParamCurveArclen, ParamCurveArea, ParamCurveExtrema, ParamCurveNearest, PathEl,
    PathSeg, Point, QuadBez, Shape,
};
use polycool::Poly;

const MAX_POINTS: usize = 131_072;
const MAX_DEGREE: usize = 16;
const MAX_DEPTH: usize = 24;
const MAX_WORK: usize = 16_000_000;

#[derive(Debug)]
pub struct SplinePart {
    pub points: Vec<Vector3>,
    pub length_xy: f64,
    pub parameters: SplineMap,
}

impl SplinePart {
    /// The curve itself instead of samples on it, one cubic for each span. `None` if a span is
    /// rational, has a degree above 3 or no length. Lines gain nothing as cubics.
    pub fn cubics(&self) -> Option<Vec<CubicBez>> {
        self.parameters.spans.iter().map(|span| match span.polynomial()? {
            PathSeg::Line(_) => None,
            curve => Some(curve.to_cubic()),
        }).collect()
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SplineBasis {
    #[default]
    Knots,
    PeriodicKnots,
    FitChord,
    FitCentripetal,
    FitUniform,
    FitLine,
}

/// One entry per nonempty knot interval, or per generated fit segment.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SplineSpan {
    pub index: usize,
    pub domain: [f64; 2],
    pub first_chord: usize,
    #[serde(skip)]
    geometry: SpanGeometry,
}

#[derive(Debug, Clone)]
enum SpanGeometry {
    Polynomial(PathSeg),
    Weighted(Box<[[f64; 3]]>),
    Unavailable,
}

impl SplineSpan {
    /// Projected Bezier controls in scene coordinates, with unmultiplied XY.
    pub fn controls_xyw(&self) -> Option<Vec<[f64; 3]>> {
        self.with_controls_xyw(<[_]>::to_vec)
    }

    /// Borrow the weighted net or expose the polynomial's control points on the stack.
    pub fn with_controls_xyw<T>(&self, visit: impl FnOnce(&[[f64; 3]]) -> T) -> Option<T> {
        let unit = |p: Point| [p.x, p.y, 1.];
        Some(match &self.geometry {
            SpanGeometry::Polynomial(PathSeg::Line(s)) => visit(&[unit(s.p0), unit(s.p1)]),
            SpanGeometry::Polynomial(PathSeg::Quad(s)) => visit(&[unit(s.p0), unit(s.p1), unit(s.p2)]),
            SpanGeometry::Polynomial(PathSeg::Cubic(s)) => {
                visit(&[unit(s.p0), unit(s.p1), unit(s.p2), unit(s.p3)])
            }
            SpanGeometry::Weighted(net) => visit(net),
            SpanGeometry::Unavailable => return None,
        })
    }

    fn polynomial(&self) -> Option<PathSeg> {
        match self.geometry {
            SpanGeometry::Polynomial(seg) => Some(seg),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FitBoundary {
    Linear,
    Natural,
    UnitTangent,
    /// The stored vector is the derivative itself (uniform knots).
    Derivative,
    Periodic,
}

/// End parameters are local to each span. Keeping them separate avoids
/// collapsing distinct samples between adjacent representable knot values.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SplineMap {
    pub basis: SplineBasis,
    #[serde(skip)]
    integral: Option<f64>,
    /// Untranslated controls for metric evaluation when placement loses precision.
    #[serde(skip)]
    pub metric_controls: Option<Box<[[f64; 4]]>>,
    #[serde(skip)]
    pub metric_error: Option<&'static str>,
    #[serde(skip)]
    pub fit_boundary: Option<[FitBoundary; 2]>,
    /// Index of this continuous part in the placed control net.
    #[serde(skip)]
    pub part_index: usize,
    pub spans: Vec<SplineSpan>,
    pub ends: Vec<f64>,
    pub projected: Vec<bool>,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct SplineInterval {
    pub span: usize,
    pub local: [f64; 2],
    pub parameters: [f64; 2],
    pub projected: bool,
    pub interpolated: bool,
}

impl SplineMap {
    /// Green integral of the continuous part closed by its end-to-start
    /// chord. Topology must establish coverage before consuming this value.
    pub fn signed_chord_area(&self) -> Option<f64> {
        self.integral.filter(|a| a.is_finite() && self.metric_error.is_none())
    }

    pub fn heap_bytes(&self) -> usize {
        self.spans.capacity() * std::mem::size_of::<SplineSpan>()
            + self.metric_controls.as_deref().map_or(0, std::mem::size_of_val)
            + self.spans.iter().map(|s| match &s.geometry {
                SpanGeometry::Weighted(c) => std::mem::size_of_val(c.as_ref()),
                _ => 0,
            }).sum::<usize>()
            + self.ends.capacity() * std::mem::size_of::<f64>()
            + self.projected.capacity() * std::mem::size_of::<bool>()
    }

    /// Fractions on the sampled chord give estimates, not curve intersections.
    pub fn interval(&self, chord: usize, fractions: [f64; 2]) -> Option<SplineInterval> {
        if !fractions.iter().all(|t| (0.0..=1.0).contains(t)) {
            return None;
        }
        let pos = self.spans.partition_point(|s| s.first_chord <= chord);
        let span = self.spans.get(pos.checked_sub(1)?)?;
        let first = chord == span.first_chord;
        let a = if first {
            0.
        } else {
            *self.ends.get(chord - 1)?
        };
        let b = *self.ends.get(chord)?;
        let local = fractions.map(|t| lerp_parameter(a, b, t));
        let [lo, hi] = span.domain;
        Some(SplineInterval {
            span: span.index,
            local,
            parameters: local.map(|t| lerp_parameter(lo, hi, t)),
            projected: *self.projected.get(chord)? || (!first && self.projected[chord - 1]),
            interpolated: fractions.iter().any(|&t| t != 0. && t != 1.),
        })
    }
}

/// Forward error bound of evaluating or subdividing a degree-n Bernstein
/// polynomial: de Casteljau and Horner-Bernstein both stay within
/// `γ(2n)·Σ|b_i|B_i(t) <= 2n·ε·max|b_i|` (Farouki & Rajan 1987, Higham §5),
/// and the monotone piece is evaluated once more after subdivision.
/// Two samples closer than this cannot be distinguished as curve points.
fn bernstein_roundoff(magnitude: f64, degree: usize) -> f64 {
    (4 * degree.max(1)) as f64 * f64::EPSILON * magnitude
}

/// Where the current span starts in its part, and the roundoff of each
/// coordinate the trace keeps. Rational blending is componentwise with a
/// shared fraction, so the error of a coordinate is bounded by that
/// coordinate's own control magnitude. X and Y share one bound so the test
/// stays invariant under rotation in the drawing plane (#999). Z has its own
/// bound: a large elevation cannot widen the XY test, and Z is compared
/// exactly where it is constant (a constant coordinate blends exactly) or
/// zeroed by the XY projection.
#[derive(Default, Debug, Clone, Copy)]
struct SpanRoundoff {
    floor: usize,
    xy: f64,
    z: f64,
}

impl SpanRoundoff {
    fn new(floor: usize, controls: &[Weighted]) -> Self {
        let degree = controls.len().saturating_sub(1);
        let (xy, z) = controls.iter().fold((0.0, 0.0), |(xy, z): (f64, f64), p| {
            (xy.max(p.0.x.abs()).max(p.0.y.abs()), z.max(p.0.z.abs()))
        });
        Self { floor, xy: bernstein_roundoff(xy, degree), z: bernstein_roundoff(z, degree) }
    }

    /// Whether two samples of this span are the same curve point.
    fn coincident(&self, a: Vector3, b: Vector3) -> bool {
        (a.x - b.x).abs() <= self.xy && (a.y - b.y).abs() <= self.xy && (a.z - b.z).abs() <= self.z
    }
}

fn lerp_parameter(a: f64, b: f64, t: f64) -> f64 {
    if t == 0. {
        a
    } else if t == 1. {
        b
    } else if a.signum() != b.signum() {
        a * (1. - t) + b * t
    } else {
        a + (b - a) * t
    }
}

#[derive(Default, Debug)]
pub struct SplineTrace {
    pub parts: Vec<SplinePart>,
    pub max_depth: usize,
    pub point_count: usize,
    work: usize,
    controls: Option<SplineControls>,
    project_xy: bool,
    metric_only: bool,
    display_only: bool,
    /// Keep the spans although only vertices are displayed.
    display_spans: bool,
    contour_tol: f64,
    basis: SplineBasis,
    integral_origin: Point,
    integral_end: Point,
    /// Vertices of the part before the current span, and its roundoff.
    span_floor: SpanRoundoff,
}

/// Projected Bézier controls in traversal order. Each entry is (x,y,z,w), with
/// weights normalized per span. Used for revision checks and spatial provenance.
pub type SplineControls = Vec<Vec<[f64; 4]>>;

/// A pen-up knot break never creates a closing stroke between parts.
pub fn spline_closed(sp: &Spline, parts: usize) -> bool {
    parts == 1 && (sp.flags.closed || sp.flags.periodic)
}

type CurveResult<T> = Result<T, &'static str>;

fn finite(p: Vector3) -> bool {
    p.x.is_finite() && p.y.is_finite() && p.z.is_finite()
}

impl SplineTrace {
    fn append(&mut self, point: Vector3, t: f64, projected: bool) -> CurveResult<()> {
        if self.metric_only {
            return if finite(point) { Ok(()) } else { Err("spline_nonfinite") };
        }
        if self.point_count >= MAX_POINTS {
            return Err("spline_point_budget");
        }
        if !finite(point) {
            return Err("spline_nonfinite");
        }
        let part = self.parts.last_mut().ok_or("spline_missing_part")?;
        if !self.display_only && !part.points.is_empty() {
            part.parameters.ends.push(t);
            part.parameters.projected.push(projected);
        }
        part.points.push(point);
        self.point_count += 1;
        Ok(())
    }

    /// Append one sample of the current span (`span_floor`: the vertex count
    /// of the part when the span began, and its Bernstein roundoff). A
    /// sample inside the evaluation roundoff of the previous vertex in every
    /// coordinate the trace keeps is the same curve point: a chord between
    /// them has no length and only exists for some orientations (an extremum
    /// root landing on a span end, or a flattening sample rounding onto it).
    /// Such a chord is merged away by noding and breaks the vertex/parameter
    /// correspondence of the integrated walk. A 3D trace keeps Z, so a run
    /// with constant XY and varying Z (a vertical segment) is a real chord.
    /// The terminal parameter wins over a sample of this span so the exact
    /// Bezier endpoint is kept; otherwise the earlier vertex is kept.
    fn append_sample(&mut self, point: Vector3, t: f64, projected: bool) -> CurveResult<()> {
        if self.metric_only {
            return self.append(point, t, projected);
        }
        let roundoff = self.span_floor;
        let display_only = self.display_only;
        let part = self.parts.last_mut().ok_or("spline_missing_part")?;
        if let Some(&last) = part.points.last() {
            if roundoff.coincident(point, last) {
                if t != 1.0 || part.points.len() <= roundoff.floor {
                    return Ok(());
                }
                part.points.pop();
                if !display_only {
                    part.parameters.ends.pop();
                    part.parameters.projected.pop();
                }
                self.point_count -= 1;
            }
        }
        self.append(point, t, projected)
    }

    fn start(&mut self, point: Vector3) -> CurveResult<()> {
        self.integral_origin = xy(point);
        self.integral_end = xy(point);
        self.parts.push(SplinePart {
            points: Vec::new(),
            length_xy: 0.0,
            parameters: SplineMap {
                basis: self.basis,
                integral: (!self.display_only).then_some(0.),
                part_index: self.parts.len(),
                ..Default::default()
            },
        });
        self.append(point, 0., false)
    }

    // Include extrema explicitly so display tolerances cannot erase bounding coordinates.
    fn polynomial(&mut self, seg: PathSeg, z: f64, scale: f64) -> CurveResult<()> {
        let tol = (scale * 1e-4).max(self.contour_tol);
        if !self.display_only {
            // Keep kurbo's subdivisions near the origin if the requested length
            // accuracy is finer than the resolution at the placement.
            let accuracy = scale * 1e-10;
            let origin = seg.start().to_vec2();
            let metric = if origin.x.abs().max(origin.y.abs()) * f64::EPSILON > accuracy {
                kurbo::Affine::translate(-origin) * seg
            } else {
                seg
            };
            self.parts.last_mut().ok_or("spline_missing_part")?.length_xy += metric.arclen(accuracy);
        }
        if self.metric_only {
            return Ok(());
        }
        for range in seg.extrema_ranges() {
            if range.start >= range.end {
                continue;
            }
            let mut result = Ok(());
            let piece = seg.subsegment(range.clone());
            // Flattening reports positions only. Project inside this extrema
            // interval, never across a return branch of the original curve.
            let mut pending = None;
            kurbo::flatten(piece.path_elements(tol), tol, |el| {
                if let PathEl::LineTo(p) = el {
                    if let Some(prev) = pending.replace(p) {
                        if result.is_ok() {
                            // Kurbo's last quadratic sample can round onto the terminal
                            // parameter just before it emits the exact Bezier endpoint.
                            let near_end = p == piece.end()
                                && (p.x.next_down()..=p.x.next_up()).contains(&prev.x)
                                && (p.y.next_down()..=p.y.next_up()).contains(&prev.y);
                            // Display consumes vertices only. Retain the projection
                            // test wherever it can suppress a duplicate endpoint.
                            let u = if self.display_only && !near_end {
                                0.
                            } else {
                                let t = piece.nearest(prev, 1e-12).t;
                                // Equal coordinates inside this monotone
                                // extrema interval cannot form another chord.
                                if near_end && (prev == p || t == 1.0) {
                                    return;
                                }
                                lerp_parameter(range.start, range.end, t)
                            };
                            result = self.append_sample(Vector3::new(prev.x, prev.y, z), u, true);
                        }
                    }
                }
            });
            result?;
            if let Some(p) = pending {
                self.append_sample(Vector3::new(p.x, p.y, z), range.end, false)?;
            }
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
    fn rational(
        &mut self,
        controls: &[Weighted],
        depth: usize,
        allowance: f64,
        range: [f64; 2],
    ) -> CurveResult<()> {
        self.max_depth = self.max_depth.max(depth);
        self.spend(controls.len().pow(2))?;
        let a = controls.first().ok_or("spline_empty_controls")?.0;
        let b = controls.last().ok_or("spline_empty_controls")?.0;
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
            self.parts.last_mut().ok_or("spline_missing_part")?.length_xy += (polygon_xy + chord_xy) * 0.5;
            // Flat enough for length does not imply containment in the
            // endpoint box. Keep extrema in both the display and scene walk.
            if !self.metric_only && (3..=4).contains(&controls.len())
                && controls[1..controls.len()-1].iter().any(|p| {
                    p.0.x < a.x.min(b.x) || p.0.x > a.x.max(b.x)
                        || p.0.y < a.y.min(b.y) || p.0.y > a.y.max(b.y)
                })
            {
                self.rational_extrema(controls, range)?;
            }
            return self.append_sample(b, range[1], false);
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
        let mid = (range[0] + range[1]) * 0.5;
        self.rational(&left[..n], depth + 1, allowance * 0.5, [range[0], mid])?;
        self.rational(&right[..n], depth + 1, allowance * 0.5, [mid, range[1]])
    }

    fn rational_extrema(&mut self, controls: &[Weighted], [lo, hi]: [f64; 2]) -> CurveResult<()> {
        let scale = controls.iter().map(|p| p.1).fold(0., f64::max);
        let power = |f: fn(Vector3) -> f64| {
            let base = f(controls[0].0);
            let value = |i: usize| (f(controls[i].0) - base) * (controls[i].1 / scale);
            bezier_power(controls.len(), value)
        };
        let w = bezier_power(controls.len(), |i| controls[i].1 / scale);
        let mut roots = Vec::new();
        for n in [power(|p| p.x), power(|p| p.y)] {
            // For N/W, the numerator of the derivative is N'W - NW'.
            // The two degree-five terms cancel identically.
            let mut coeff = [0.; 5];
            for i in 1..4 {
                for j in 0..i {
                    coeff[i+j-1] += (i-j) as f64 * (n[i]*w[j] - w[i]*n[j]);
                }
            }
            let poly = Poly::new(coeff);
            if poly.is_finite() && poly.max_abs_coefficient() > 0. {
                roots.extend(poly.roots_between(0., 1., 16. * f64::EPSILON));
            }
        }
        roots.sort_by(f64::total_cmp);
        let mut prev = lo;
        for t in roots {
            let u = lerp_parameter(lo, hi, t);
            if !(prev < u && u < hi) {
                continue;
            }
            let mut net = [Weighted::default(); 4];
            net[..controls.len()].copy_from_slice(controls);
            for k in (1..controls.len()).rev() {
                for i in 0..k {
                    net[i] = net[i].blend(net[i+1], t)?;
                }
            }
            self.append_sample(net[0].0, u, false)?;
            prev = u;
        }
        Ok(())
    }

    fn bezier(
        &mut self,
        controls: &mut [Weighted],
        split: bool,
        index: usize,
        domain: [f64; 2],
    ) -> CurveResult<()> {
        if let Some(parts) = self.controls.as_mut() {
            if split || parts.is_empty() {
                parts.push(Vec::new());
            }
            let scale = controls.iter().map(|p| p.1).fold(0.0, f64::max);
            parts
                .last_mut()
                .ok_or("spline_missing_controls")?
                .extend(controls.iter().map(|p| [p.0.x, p.0.y, p.0.z, p.1 / scale]));
            if !self.project_xy {
                return Ok(());
            }
            // This span is scratch space. Preserve Z in the control net above,
            // then use exactly the same XY flatness and arclength tests as before.
            for p in controls.iter_mut() {
                p.0.z = 0.;
            }
        }
        let first = controls[0];
        if split || self.parts.is_empty() {
            self.start(first.0)?;
        }
        let part = self.parts.last_mut().ok_or("spline_missing_part")?;
        self.span_floor = SpanRoundoff::new(part.points.len(), controls);
        let map = &mut part.parameters;
        let a = xy(first.0);
        let b = xy(controls[controls.len()-1].0);
        if self.integral_end != a {
            map.integral = None;
        }
        self.integral_end = b;
        let keep_span = !self.metric_only && (!self.display_only || self.display_spans);
        if keep_span {
            map.spans.push(SplineSpan {
                index,
                domain,
                first_chord: map.ends.len(),
                geometry: SpanGeometry::Unavailable,
            });
        }
        if controls.len() > 4
            || controls
                .iter()
                .any(|p| p.1 != first.1 || p.0.z != first.0.z)
        {
            let previous = part.length_xy;
            let verified = if !self.display_only && controls.len() <= 4 {
                let net = controls.iter().map(|p| [p.0.x, p.0.y, p.1]).collect();
                let span = SplineSpan {
                    index, domain, first_chord: map.ends.len(), geometry: SpanGeometry::Weighted(net),
                };
                let metrics = span.measure_piece(0., 1.);
                if !self.metric_only {
                    *map.spans.last_mut().ok_or("spline_missing_span")? = span;
                }
                metrics
            } else { None };
            // Keep subdivision and its limits unchanged. Only replace the
            // chord/polygon estimate when both quadratures agreed.
            self.rational(controls, 0, 0.0, [0., 1.])?;
            let part = self.parts.last_mut().ok_or("spline_missing_part")?;
            if let Some((_, delta, length)) = verified {
                part.length_xy = previous + length;
                let o = self.integral_origin;
                part.parameters.integral = part.parameters.integral.map(|v| v + delta + (a-o).cross(b-o)*0.5);
            } else {
                part.parameters.integral = None;
            }
            return Ok(());
        }
        let scale = controls
            .windows(2)
            .map(|w| xy(w[1].0).distance(xy(w[0].0)))
            .sum::<f64>();
        if !scale.is_finite() {
            return Err("spline_nonfinite");
        }
        if scale <= f64::MIN_POSITIVE {
            return self.append(controls.last().ok_or("spline_empty_controls")?.0, 1., false);
        }
        let seg = match controls {
            [a, b] => PathSeg::Line(Line::new(xy(a.0), xy(b.0))),
            [a, b, c] => PathSeg::Quad(QuadBez::new(xy(a.0), xy(b.0), xy(c.0))),
            [a, b, c, d] => PathSeg::Cubic(CubicBez::new(xy(a.0), xy(b.0), xy(c.0), xy(d.0))),
            _ => unreachable!(),
        };
        if let Some(sum) = &mut map.integral {
            // With the first point as origin, the closing chord contributes zero.
            *sum += (kurbo::Affine::translate(-self.integral_origin.to_vec2()) * seg).signed_area();
        }
        if self.metric_only {
            return self.polynomial(seg, first.0.z, scale);
        }
        if keep_span {
            map.spans.last_mut().ok_or("spline_missing_span")?.geometry = SpanGeometry::Polynomial(seg);
        }
        let start = self.parts.last().ok_or("spline_missing_part")?.points.len();
        self.polynomial(seg, first.0.z, scale)?;
        // A constant Bezier coordinate is exact. One ulp of flattening drift
        // can turn a returning line into a nonzero-area ring after placement.
        let fixed_x = controls.iter().all(|p| p.0.x == first.0.x);
        let fixed_y = controls.iter().all(|p| p.0.y == first.0.y);
        if fixed_x || fixed_y {
            for p in &mut self.parts.last_mut().ok_or("spline_missing_part")?.points[start..] {
                if fixed_x {
                    p.x = first.0.x;
                }
                if fixed_y {
                    p.y = first.0.y;
                }
            }
        }
        Ok(())
    }

    fn single(self) -> Vec<Vector3> {
        if self.parts.len() == 1 {
            self.parts
                .into_iter()
                .next()
                .map(|part| part.points)
                .unwrap_or_default()
        } else {
            // A flat point list cannot represent pen-up moves.
            Vec::new()
        }
    }
}

fn bezier_power(n: usize, f: impl Fn(usize) -> f64) -> [f64; 4] {
    let (a, b, c) = (f(0), f(1), f(2));
    let (ab, bc) = (b-a, c-b);
    if n == 3 {
        [a, 2.*ab, bc-ab, 0.]
    } else {
        [a, 3.*ab, 3.*(bc-ab), (f(3)-c) - 2.*bc + ab]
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

/// Capture placed controls and trace the XY projection during one decomposition.
pub fn trace_spline_xy_with_controls(
    sp: &Spline,
    map: impl Fn(Vector3) -> Vector3,
) -> CurveResult<(SplineTrace, SplineControls)> {
    let sink = SplineTrace {
        controls: Some(Vec::new()),
        project_xy: true,
        ..Default::default()
    };
    let mut trace = trace_spline_into(sp, map, sink)?;
    let controls = trace.controls.take().ok_or("missing_spline_controls")?;
    Ok((trace, controls))
}

/// Use the same relative accuracy as polynomial arclength. When translation
/// would dominate it, keep metric evaluation separate from the world-space trace.
pub fn trace_placed_spline(
    sp: &Spline,
    world: crate::transform::Mat4,
) -> CurveResult<(SplineTrace, SplineControls)> {
    trace_placement(sp, world, |map, sink| trace_spline_into(sp, map, sink))
}

fn trace_placement(
    sp: &Spline,
    world: crate::transform::Mat4,
    mut evaluate: impl FnMut(&dyn Fn(Vector3) -> Vector3, SplineTrace) -> CurveResult<SplineTrace>,
) -> CurveResult<(SplineTrace, SplineControls)> {
    let origin = world.transform_point(Vector3::ZERO);
    let magnitude = origin.x.abs().max(origin.y.abs()).max(origin.z.abs());
    let points = if sp.control_points.is_empty() { &sp.fit_points } else { &sp.control_points };
    let needs_local = magnitude > 0. && points.len() <= MAX_POINTS && points.windows(2).any(|ab| {
        let chord = world.transform_vector(ab[1] - ab[0]);
        let xy = chord.x.hypot(chord.y);
        let size = if xy > 0. { xy } else { chord.z.abs() };
        size > 0. && magnitude * f64::EPSILON > size * 1e-10
    });
    let mut trace = evaluate(&|p| world.transform_point(p), SplineTrace {
        controls: Some(Vec::new()),
        project_xy: true,
        ..Default::default()
    })?;
    let controls = trace.controls.take().ok_or("missing_spline_controls")?;
    if needs_local {
        // Changing where flattening takes place can change the topology of
        // near-coincident edges. Preserve world-space sampling and provenance.
        let sink = SplineTrace {
            controls: Some(Vec::new()),
            project_xy: true,
            metric_only: true,
            ..Default::default()
        };
        let metric = evaluate(&|p| world.transform_vector(p), sink);
        if let Err(reason) = attach_metrics(&mut trace, &controls, metric) {
            for part in &mut trace.parts {
                part.parameters.metric_error = Some(reason);
            }
        }
    }
    Ok((trace, controls))
}

// Validate the whole insertion before replacing any lengths. A failed metric
// refinement must leave all rendered parts and their source maps intact.
fn attach_metrics(
    trace: &mut SplineTrace,
    controls: &SplineControls,
    metric: CurveResult<SplineTrace>,
) -> CurveResult<()> {
    let metric = metric?;
    let nets = metric.controls.ok_or("missing_spline_controls")?;
    if trace.parts.len() != metric.parts.len()
        || trace.parts.len() != nets.len()
        || nets.len() != controls.len()
        || nets.iter().zip(controls).any(|(a, b)| a.len() != b.len())
    {
        return Err("missing_spline_controls");
    }
    if metric.parts.iter().any(|p| !p.length_xy.is_finite())
        || nets.iter().flatten().flatten().any(|v| !v.is_finite())
    {
        return Err("spline_nonfinite");
    }
    for ((part, local), net) in trace.parts.iter_mut().zip(metric.parts).zip(nets) {
        part.length_xy = local.length_xy;
        part.parameters.integral = local.parameters.integral;
        part.parameters.metric_controls = Some(net.into_boxed_slice());
    }
    Ok(())
}

pub fn spline_controls(
    sp: &Spline,
    map: impl Fn(Vector3) -> Vector3,
) -> CurveResult<SplineControls> {
    let sink = SplineTrace {
        controls: Some(Vec::new()),
        ..Default::default()
    };
    trace_spline_into(sp, map, sink)?
        .controls
        .ok_or("missing_spline_controls")
}

/// Controls for comparing revisions, separate from the degree-one spans used for measurement.
#[derive(Debug)]
pub struct SplineComparison {
    pub controls: SplineControls,
    /// `true` when `controls` is the degree-elevated cubic net of a natural
    /// open two-point fit: a cubic fit with no stored controls, not closed or
    /// periodic, and no usable end tangents, whose single linear span was
    /// elevated to the clamped cubic a DXF writer materializes for it. That net
    /// comes from direct interpolation rather than a fit solve, so callers that
    /// compare it with a materialized cubic hold it to ULP-level rounding.
    /// Every other spline, including a two-point fit with a tangent or a
    /// closed flag, keeps its traced net and reports `false`.
    pub elevated_fit_line: bool,
}

pub fn spline_comparison(
    sp: &Spline,
    map: impl Fn(Vector3) -> Vector3,
) -> CurveResult<SplineComparison> {
    let mut controls = spline_controls(sp, map)?;
    // A two-point fit without usable end tangents traces as one linear span,
    // and DXF materializes that open segment as a clamped cubic. Elevate only
    // that case: stored controls, another degree, closed or periodic flags and
    // explicit end tangents keep their own nets. Coincident fit points never
    // get here, because the fit cleanup rejects them before tracing.
    let natural_ends = fit_end_tangents(sp).iter().all(Option::is_none);
    let open_fit = sp.control_points.is_empty() && !sp.flags.closed && !sp.flags.periodic;
    let mut elevated_fit_line = false;
    if open_fit && sp.degree == 3 && natural_ends {
        if let [part] = controls.as_mut_slice() {
            if let &[a, b] = part.as_slice() {
                let third = |p: [f64; 4], q: [f64; 4]| {
                    std::array::from_fn(|i| lerp_parameter(p[i], q[i], 1. / 3.))
                };
                *part = vec![a, third(a, b), third(b, a), b];
                elevated_fit_line = true;
            }
        }
    }
    Ok(SplineComparison { controls, elevated_fit_line })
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
                let trace = SplineTrace {
                    basis: SplineBasis::PeriodicKnots,
                    ..trace
                };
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
    let [start_tangent, end_tangent] = fit_end_tangents(sp);
    trace_fit(
        &sp.fit_points,
        sp.flags.closed || sp.flags.periodic,
        start_tangent,
        end_tangent,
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
    eval_hatch_spline_edge_2d_checked(se).unwrap_or_default()
}

/// Like [`eval_hatch_spline_edge_2d`] but returns the same error codes as [`trace_spline`]
/// (e.g. `spline_degree_exceeds_limit`) instead of an empty point list.
pub fn eval_hatch_spline_edge_2d_checked(
    se: &acadrust::entities::hatch::SplineEdge,
) -> CurveResult<Vec<(f64, f64)>> {
    let ctrl: Vec<(f64, f64)> = se.control_points.iter().map(|p| (p.x, p.y)).collect();
    let weights: Vec<f64> = if se.rational {
        se.control_points.iter().map(|p| p.z).collect()
    } else {
        Vec::new()
    };
    let fits: Vec<(f64, f64)> = se.fit_points.iter().map(|p| (p.x, p.y)).collect();
    eval_nurbs_2d_raw_checked(se.degree, &se.knots, &ctrl, &weights, &fits, se.periodic)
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
    eval_nurbs_2d_raw_checked(degree, knots, control_points, weights, fit_points, closed)
        .unwrap_or_default()
}

/// Like [`eval_nurbs_2d_raw`] but surfaces the evaluation error code.
pub fn eval_nurbs_2d_raw_checked(
    degree: i32,
    knots: &[f64],
    control_points: &[(f64, f64)],
    weights: &[f64],
    fit_points: &[(f64, f64)],
    closed: bool,
) -> CurveResult<Vec<(f64, f64)>> {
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
    trace.map(|t| t.single().into_iter().map(|p| (p.x, p.y)).collect())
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

/// The derivatives at the two ends of a fit-point curve, `None` for a natural
/// end. AutoCAD stores a unit vector with chord-length knots, but the full
/// derivative with uniform ones, where each fit segment has length 1.
pub fn fit_end_tangents(sp: &Spline) -> [Option<Vector3>; 2] {
    [sp.begin_tangent, sp.end_tangent].map(|v| {
        nonzero_tangent(v).map(|unit| if sp.knot_parameterization == 2 { v } else { unit })
    })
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
    trace: SplineTrace,
) -> CurveResult<SplineTrace> {
    trace_knot_spans(degree, knots, controls, weights, map, trace, None)
}

fn validate_knots(degree: i32, knots: &[f64], controls: &[Vector3], weights: &[f64]) -> CurveResult<usize> {
    let n = controls.len();
    if degree > MAX_DEGREE as i32 {
        return Err("spline_degree_exceeds_limit");
    }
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
    Ok(d)
}

fn knot_fraction(knots: &[f64], d: usize, i: usize, r: usize, k: usize, u: f64) -> f64 {
    let a = knots[i - d + k];
    let b = knots[i + k + 1 - r];
    (u - a) / (b - a)
}

fn trace_knot_spans(
    degree: i32,
    knots: &[f64],
    controls: &[Vector3],
    weights: &[f64],
    map: impl Fn(Vector3) -> Vector3,
    mut trace: SplineTrace,
    prepared: Option<&[f64]>,
) -> CurveResult<SplineTrace> {
    let n = controls.len();
    let d = validate_knots(degree, knots, controls, weights)?;
    let mut blends = prepared.map(|values| values.iter());
    let mut src = [Weighted::default(); MAX_DEGREE + 1];
    let mut bez = src;
    if n > 64 && !trace.metric_only && (trace.controls.is_none() || trace.project_xy) {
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
                    let t = match &mut blends {
                        Some(values) => *values.next().ok_or("spline_invalid_knots")?,
                        None => knot_fraction(knots, d, i, r, k, u),
                    };
                    work[k] = work[k - 1].blend(work[k], t)?;
                }
            }
            *ctrl = work[d];
        }
        let index = if trace.basis == SplineBasis::PeriodicKnots {
            i - d
        } else {
            i
        };
        trace.bezier(&mut bez[..=d], knots[i - d] == lo, index, [lo, hi])?;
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
    let (pts, is_periodic) = fit_points(raw_fit_points, closed_flag, start_tangent, end_tangent)?;
    if pts.len() == 2 && start_tangent.is_none() && end_tangent.is_none() {
        trace.basis = SplineBasis::FitLine;
        trace.bezier(
            &mut [pts[0], pts[1]].map(|p| Weighted(map(p), 1.0)),
            true,
            0,
            [0., 1.],
        )?;
        if let Some(part) = trace.parts.first_mut() {
            part.parameters.fit_boundary = Some([FitBoundary::Linear; 2]);
        }
        return Ok(trace);
    }

    let boundary = fit_cubics(&pts, is_periodic, start_tangent, end_tangent, parameterization,
        |i, controls, domain, basis| {
            trace.basis = basis;
            trace.bezier(&mut controls.map(|p| Weighted(map(p), 1.)), false, i, domain)
        })?;
    if let Some(part) = trace.parts.first_mut() {
        part.parameters.fit_boundary = Some(boundary);
    }
    Ok(trace)
}

fn fit_points(
    raw_fit_points: &[Vector3],
    closed_flag: bool,
    start_tangent: Option<Vector3>,
    end_tangent: Option<Vector3>,
) -> CurveResult<(std::borrow::Cow<'_, [Vector3]>, bool)> {
    if raw_fit_points.len() > MAX_POINTS || raw_fit_points.iter().any(|&p| !finite(p)) {
        return Err("spline_invalid_fit");
    }
    // Most fits can borrow the reader's points unchanged.
    let mut pts = std::borrow::Cow::Borrowed(raw_fit_points);
    if pts.windows(2).any(|w| w[0] == w[1]) {
        pts.to_mut().dedup();
    }
    if pts.len() < 2 {
        return Err("spline_invalid_fit");
    }
    let first = pts[0];
    let last = *pts.last().ok_or("spline_invalid_fit")?;
    let is_periodic =
        closed_flag && pts.len() >= 3 && start_tangent.is_none() && end_tangent.is_none();
    if is_periodic && first != last {
        pts.to_mut().push(first);
    }

    Ok((pts, is_periodic))
}

/// Materialized clamped cubic B-spline (Scenario 1 control points + clamped knots).
#[derive(Clone, Debug, PartialEq)]
pub struct ClampedCubicNurbs {
    pub control_points: Vec<Vector3>,
    pub knots: Vec<f64>,
    pub closed: bool,
}

/// Interpolate planar/3D fit points with a $C^2$ cubic spline and materialize it as a
/// clamped cubic B-spline (multiplicity-3 interior knots, multiplicity-4 clamped ends)
/// with empty `fit_points`. Reuses the exact Thomas / Sherman-Morrison solvers used for
/// CAD readback conservation, avoiding DWG Scenario 2 and `acadrust#234` fit-point pitfalls.
pub fn fit_cubic_to_clamped_nurbs(
    raw_fit_points: &[Vector3],
    closed: bool,
    start_tangent: Option<Vector3>,
    end_tangent: Option<Vector3>,
    parameterization: i32,
) -> CurveResult<ClampedCubicNurbs> {
    if raw_fit_points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite()) {
        return Err("spline_invalid_fit");
    }
    let mut cleaned: Vec<Vector3> = Vec::with_capacity(raw_fit_points.len() + 1);
    for &p in raw_fit_points {
        if cleaned.last().copied() != Some(p) {
            cleaned.push(p);
        }
    }
    if closed && cleaned.len() >= 2 && cleaned.first() == cleaned.last() {
        cleaned.pop();
    }
    let min_pts = if closed { 3 } else { 2 };
    if cleaned.len() < min_pts {
        return Err("spline_invalid_fit");
    }
    let (pts, is_periodic) = fit_points(&cleaned, closed, start_tangent, end_tangent)?;
    if pts.windows(2).any(|w| {
        let d = w[1] - w[0];
        d.x.hypot(d.y).hypot(d.z) <= 0.0
    }) {
        return Err("spline_invalid_fit");
    }
    let mut control_points = Vec::with_capacity(3 * pts.len());
    let mut knots = Vec::with_capacity(3 * pts.len() + 4);
    let mut last_hi = 0.0;
    fit_cubics(
        &pts,
        is_periodic,
        start_tangent,
        end_tangent,
        parameterization,
        |i, [a, c1, c2, b], [lo, hi], _| {
            if i == 0 {
                control_points.extend_from_slice(&[a, c1, c2, b]);
                knots.extend_from_slice(&[lo, lo, lo, lo, hi, hi, hi]);
            } else {
                control_points.extend_from_slice(&[c1, c2, b]);
                knots.extend_from_slice(&[hi, hi, hi]);
            }
            last_hi = hi;
            Ok(())
        },
    )?;
    knots.push(last_hi);
    Ok(ClampedCubicNurbs {
        control_points,
        knots,
        closed,
    })
}

fn fit_cubics(
    pts: &[Vector3],
    is_periodic: bool,
    start_tangent: Option<Vector3>,
    end_tangent: Option<Vector3>,
    parameterization: i32,
    mut emit: impl FnMut(usize, [Vector3; 4], [f64; 2], SplineBasis) -> CurveResult<()>,
) -> CurveResult<[FitBoundary; 2]> {
    let n = pts.len();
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

    let periodic = is_periodic && n >= 4;
    let second = if periodic {
        solve_periodic_second_derivs_3d(&h, pts)
    } else {
        solve_clamped_or_natural_second_derivs_3d(&h, pts, start_tangent, end_tangent)
    };

    let basis = match parameterization {
        0 => SplineBasis::FitChord,
        1 => SplineBasis::FitCentripetal,
        2 => SplineBasis::FitUniform,
        _ => return Err("spline_custom_parameterization"),
    };
    let mut lo = 0.;
    for i in 0..n - 1 {
        let a = pts[i];
        let b = pts[i + 1];
        let m0 = second[i];
        let m1 = second[i + 1];
        let scale = h[i] * h[i] / 18.0;
        let c1 = a + (b - a) / 3.0 - (m0 * 2.0 + m1) * scale;
        let c2 = b + (a - b) / 3.0 - (m1 * 2.0 + m0) * scale;
        let hi = lo + h[i];
        emit(i, [a, c1, c2, b], [lo, hi], basis)?;
        lo = hi;
    }
    let boundary = if periodic {
        [FitBoundary::Periodic; 2]
    } else {
        [start_tangent, end_tangent].map(|t| {
            match t {
                Some(_) if parameterization == 2 => FitBoundary::Derivative,
                Some(_) => FitBoundary::UnitTangent,
                None => FitBoundary::Natural,
            }
        })
    };
    Ok(boundary)
}

/// Factorize a tridiagonal matrix `(a, b, c)` ONCE via Thomas LU (`cp`, `inv_denom`) and solve
/// multiple RHS vectors in O(n) each with zero redundant divisions.
struct ThomasFactor {
    a: Vec<f64>,
    cp: Vec<f64>,
    inv_denom: Vec<f64>,
}

impl ThomasFactor {
    fn new(a: Vec<f64>, b: &[f64], c: &[f64]) -> Self {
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
        Self { a, cp, inv_denom }
    }

    fn solve_in_place<T>(&self, x: &mut [T])
    where
        T: Copy + std::ops::Mul<f64, Output = T> + std::ops::Sub<Output = T>,
    {
        let n = self.cp.len();
        debug_assert_eq!(x.len(), n);
        x[0] = x[0] * self.inv_denom[0];
        for i in 1..n {
            x[i] = (x[i] - x[i - 1] * self.a[i]) * self.inv_denom[i];
        }
        for i in (0..(n - 1)).rev() {
            x[i] = x[i] - x[i + 1] * self.cp[i];
        }
    }
}

/// Solve Natural/Clamped $C^2$ cubic spline second derivatives for `(X, Y, Z)` simultaneously
/// using a single shared Thomas LU factorization.
fn solve_clamped_or_natural_second_derivs_3d(
    h: &[f64],
    pts: &[Vector3],
    start_t: Option<Vector3>,
    end_t: Option<Vector3>,
) -> Vec<Vector3> {
    let n = pts.len();
    if n < 2 {
        return vec![Vector3::new(0., 0., 0.); n];
    }
    let mut a = vec![0.0; n];
    let mut b = vec![0.0; n];
    let mut c = vec![0.0; n];
    let mut rhs = vec![Vector3::new(0., 0., 0.); n];

    if let Some(t0) = start_t {
        b[0] = 2.0 * h[0];
        c[0] = h[0];
        let inv_h0 = 1.0 / h[0];
        rhs[0] = ((pts[1] - pts[0]) * inv_h0 - t0) * 6.0;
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
        rhs[i] = ((pts[i + 1] - pts[i]) * inv_hi - (pts[i] - pts[i - 1]) * inv_hm) * 6.0;
    }

    if let Some(tn) = end_t {
        let hl = h[n - 2];
        let inv_hl = 1.0 / hl;
        a[n - 1] = hl;
        b[n - 1] = 2.0 * hl;
        rhs[n - 1] = (tn - (pts[n - 1] - pts[n - 2]) * inv_hl) * 6.0;
    } else {
        b[n - 1] = 1.0;
    }

    ThomasFactor::new(a, &b, &c).solve_in_place(&mut rhs);
    rhs
}

/// Solve Periodic $C^2$ cubic spline for `(X, Y, Z)` simultaneously via Sherman-Morrison
/// using a single shared Thomas LU factorization & shared `z_sol`.
fn solve_periodic_second_derivs_3d(h: &[f64], pts: &[Vector3]) -> Vec<Vector3> {
    let n = pts.len();
    let m = n - 1;
    if m < 3 {
        return vec![Vector3::new(0., 0., 0.); n];
    }
    let mut a = vec![0.0; m];
    let mut b = vec![0.0; m];
    let mut c = vec![0.0; m];
    let mut rhs = vec![Vector3::new(0., 0., 0.); n];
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
        rhs[i] = ((pts[next] - pts[i]) * inv_hi - (pts[i] - pts[prev]) * inv_hp) * 6.0;
    }

    let alpha = c[m - 1];
    let beta = a[0];
    let gamma = -b[0];
    if gamma.abs() < 1e-12 {
        return vec![Vector3::new(0., 0., 0.); n];
    }
    let mut b_mod = b;
    b_mod[0] -= gamma;
    b_mod[m - 1] -= alpha * beta / gamma;
    a[0] = 0.0;
    c[m - 1] = 0.0;

    let fac = ThomasFactor::new(a, &b_mod, &c);
    let mut z_sol = vec![0.0; m];
    z_sol[0] = gamma;
    z_sol[m - 1] = alpha;
    fac.solve_in_place(&mut z_sol);
    let v_dot_z = z_sol[0] + (beta / gamma) * z_sol[m - 1];
    let inv_denom = if (1.0 + v_dot_z).abs() > 1e-12 {
        1.0 / (1.0 + v_dot_z)
    } else {
        0.0
    };

    fac.solve_in_place(&mut rhs[..m]);
    let factor = (rhs[0] + rhs[m - 1] * (beta / gamma)) * inv_denom;
    for i in 0..m {
        rhs[i] = rhs[i] - factor * z_sol[i];
    }
    rhs[m] = rhs[0];
    rhs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_cutoff_keeps_the_native_arc_available() {
        let a = [0., 0.];
        let b = [4.6e-11, 0.];
        assert!(super::bulge_arc(a, b, -7.62).is_some());
        assert!(super::drawable_bulge_arc(a, b, -7.62).is_none());
        assert!(super::drawable_bulge_arc(a, [1e-9, 0.], -7.62).is_some());
        assert!(placed_bulge_arc(a, b, -7.62, [0., 1., -100., 0.]).is_some());
        assert!(placed_bulge_arc(a, b, -7.62, [1., 0., 0., 100.]).is_none());
    }

    #[test]
    fn signed_bulges_preserve_endpoints_and_sagitta() {
        for b in [1.0, -1.0, 2.0, -2.0, 0.125, -0.125] {
            let mut pts = Vec::new();
            visit_bulge_segment([0., 0.], [10., 0.], b, |_, _| 4, |p| pts.push(p));
            assert_eq!(pts.len(), 4);
            assert_eq!(pts[3], [10., 0.]);
            assert!((pts[1][0] - 5.).abs() < 1e-12);
            assert!((pts[1][1] + 5. * b).abs() < 1e-12);
        }
        for b in [0., f64::NAN, f64::INFINITY] {
            let mut pts = Vec::new();
            append_bulge_arc_pts(&mut pts, [0., 0.], [10., 0.], b);
            assert_eq!(pts, [[10., 0.]]);
        }
        let verts = [([0., 0.], 1.), ([10., 0.], 1.)];
        let pts = tessellate_ocs_bulge_poly(&verts, true, 0., Vector3::new(0., 0., -1.));
        assert_eq!(pts.len(), 36);
        assert_eq!(pts[18], [-10., 0.]);
        assert!((pts[9][1] + 5.).abs() < 1e-12);
    }

    #[test]
    fn control_view_borrows_weights_and_preserves_polynomial_order() {
        let points = [Point::new(1., 2.), Point::new(3., 4.), Point::new(5., 6.), Point::new(7., 8.)];
        let mut span = SplineSpan {
            index: 3,
            domain: [0., 1.],
            first_chord: 0,
            geometry: SpanGeometry::Unavailable,
        };
        assert!(span.controls_xyw().is_none());
        let [a, b, c, d] = points;
        for (n, seg) in [
            (2, PathSeg::Line(Line::new(a, b))),
            (3, PathSeg::Quad(QuadBez::new(a, b, c))),
            (4, PathSeg::Cubic(CubicBez::new(a, b, c, d))),
        ] {
            span.geometry = SpanGeometry::Polynomial(seg);
            assert_eq!(span.controls_xyw().unwrap(), points.map(|p| [p.x, p.y, 1.])[..n]);
        }
        let net: Box<[[f64; 3]]> = Box::new([[1., 2., 1.], [3., 4., 0.5], [5., 6., 1.]]);
        let ptr = net.as_ptr();
        span.geometry = SpanGeometry::Weighted(net);
        assert_eq!(span.with_controls_xyw(|net| net.as_ptr()), Some(ptr));
        assert_eq!(span.controls_xyw().unwrap()[1], [3., 4., 0.5]);
    }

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

    /// #999: an extremum root on a knot (t≈4e-17) or a flattening sample that
    /// rounds onto a span end must not leave a roundoff-length chord. Noding
    /// drops such a chord and the face loses its integrated area.
    #[test]
    fn extrema_on_knots_leave_no_roundoff_chord() {
        fn uniform_knots(count: usize) -> Vec<f64> {
            let mut knots = vec![0.; 4];
            knots.extend((1..count - 3).map(|i| i as f64 / (count - 3) as f64));
            knots.extend([1.; 4]);
            knots
        }
        fn check(controls: Vec<Vector3>, weights: Option<Vec<f64>>) -> usize {
            let count = controls.len();
            let roundoff = 12. * f64::EPSILON
                * controls.iter().fold(0., |m: f64, p| m.max(p.x.abs()).max(p.y.abs()));
            let (first, last) = (controls[0], controls[count - 1]);
            let mut sp = Spline::from_control_points(3, controls);
            sp.knots = uniform_knots(count);
            if let Some(w) = weights {
                sp.weights = w;
            }
            let trace = trace_spline(&sp, |p| p).unwrap();
            assert_eq!(trace.parts.len(), 1);
            let part = &trace.parts[0];
            let map = &part.parameters;
            assert_eq!(part.points.first(), Some(&first));
            assert_eq!(part.points.last(), Some(&last));
            assert_eq!(map.ends.len() + 1, part.points.len());
            assert_eq!(map.ends.len(), map.projected.len());
            for (k, w) in part.points.windows(2).enumerate() {
                assert!(
                    (w[1].x - w[0].x).abs().max((w[1].y - w[0].y).abs()) > roundoff,
                    "roundoff chord {k}: {:?} -> {:?}", w[0], w[1],
                );
            }
            // Local parameters increase strictly inside every span.
            for (i, span) in map.spans.iter().enumerate() {
                let end = map.spans.get(i + 1).map_or(map.ends.len(), |s| s.first_chord);
                let local = &map.ends[span.first_chord..end];
                assert!(local.first().is_some_and(|&t| t > 0.));
                assert!(local.windows(2).all(|p| p[0] < p[1]), "{local:?}");
                assert_eq!(local.last(), Some(&1.));
            }
            part.points.len()
        }
        for waves in [5usize, 8, 20] {
            let base: Vec<_> = (0..waves)
                .map(|i| (i as f64, if i % 2 == 1 { 8. } else { -8. }))
                .chain([(waves as f64 - 1., -20.), (0., -20.)])
                .collect();
            let placed = |angle: f64, scale: f64, shift: f64| {
                let (s, c) = angle.sin_cos();
                base.iter()
                    .map(|&(x, y)| Vector3::new(
                        (x * c - y * s) * scale + shift, (x * s + y * c) * scale - 2. * shift, 0.,
                    ))
                    .collect::<Vec<_>>()
            };
            // Axis aligned (every Y extremum on a knot), a quarter turn, a
            // mirror, sub-micron and kilometre scales, and a far placement.
            let axis = check(placed(0., 1., 0.), None);
            assert_eq!(check(placed(0., 1e-6, 0.), None), axis);
            assert_eq!(check(placed(0., 1e6, 0.), None), axis);
            check(placed(std::f64::consts::FRAC_PI_2, 1., 0.), None);
            check(base.iter().map(|&(x, y)| Vector3::new(-x, y, 0.)).collect(), None);
            check(placed(0., 1., 1e6), None);
            // A 3D trace keeps a constant elevation exactly, so Z never
            // separates roundoff duplicates and never widens the XY test.
            for elevation in [250., -1e6, 1e12] {
                let lifted = placed(0., 1., 0.).into_iter()
                    .map(|p| Vector3::new(p.x, p.y, elevation))
                    .collect();
                assert_eq!(check(lifted, None), axis);
            }
            for k in 0..64 {
                check(placed(std::f64::consts::TAU * k as f64 / 64., 1., 0.), None);
            }
            // Weighted spans reach the same roots through rational_extrema.
            let weights = (0..base.len()).map(|i| 1. + (i % 3) as f64 * 0.5).collect();
            check(placed(0., 1., 0.), Some(weights));
        }
        // Exact controls of ezdxf's 1.5 rad rotation: the flattening sample
        // two ulps before the span end used to survive as its own vertex.
        let rotated = [
            (7.979959892832436, -0.5658976133416233), (-7.909222691164732, 1.5633925999456777),
            (8.121434296167841, 1.4290923598664858), (-7.767748287829327, 3.5583825731537866),
            (8.262908699503248, 3.4240823330745944), (20.232848538751902, 2.5752359130621594),
            (19.94989973208109, -1.4147440333540582),
        ];
        check(rotated.iter().map(|&(x, y)| Vector3::new(x, y, 0.)).collect(), None);
    }

    /// Clamped uniform knots for `count` controls of the given degree.
    fn clamped_knots(degree: usize, count: usize) -> Vec<f64> {
        let spans = count - degree;
        let mut knots = vec![0.; degree + 1];
        knots.extend((1..spans).map(|i| i as f64 / spans as f64));
        knots.resize(knots.len() + degree + 1, 1.);
        knots
    }

    /// Vertex/parameter correspondence of every part of a full trace.
    fn assert_trace_parameters(trace: &SplineTrace) {
        for part in &trace.parts {
            let map = &part.parameters;
            assert_eq!(map.ends.len() + 1, part.points.len());
            assert_eq!(map.ends.len(), map.projected.len());
        }
    }

    /// Review of #1004: the roundoff merge compares every coordinate the
    /// trace keeps. A riser (constant XY, varying Z) of a 3D trace is a real
    /// chord: its vertices and its terminal endpoint must survive, under any
    /// rotation in the drawing plane, at any scale and placement.
    #[test]
    fn vertical_risers_keep_vertices_in_3d_traces() {
        // Degree 1: up, across, down. Both risers run through `rational`.
        let stairs = [(0., 0., 0.), (0., 0., 10.), (10., 0., 10.), (10., 0., 0.)];
        for (scale, shift, elevation) in [
            (1., 0., 0.), (1e-6, 0., 0.), (1e6, 0., 0.), (1., 1e6, 0.), (1e-3, 1e6, -5e5),
        ] {
            for k in 0..16 {
                let (s, c) = (std::f64::consts::TAU * k as f64 / 16.).sin_cos();
                let controls: Vec<_> = stairs.iter()
                    .map(|&(x, y, z)| Vector3::new(
                        (x * c - y * s) * scale + shift,
                        (x * s + y * c) * scale - 2. * shift,
                        z * scale + elevation,
                    ))
                    .collect();
                let mut sp = Spline::from_control_points(1, controls.clone());
                sp.knots = clamped_knots(1, controls.len());
                let trace = trace_spline(&sp, |p| p).unwrap();
                assert_trace_parameters(&trace);
                let pts = eval_spline_3d(&sp);
                assert_eq!(pts.len(), controls.len(), "scale {scale} shift {shift} turn {k}: {pts:?}");
                let magnitude = controls.iter()
                    .fold(0., |m: f64, p| m.max(p.x.abs()).max(p.y.abs()).max(p.z.abs()));
                for (p, q) in pts.iter().zip(&controls) {
                    assert!((*p - *q).length() <= 64. * f64::EPSILON * magnitude, "{p:?} != {q:?}");
                }
                assert_eq!(pts.last(), controls.last());
                let length = polyline_len_3d(&pts);
                // Placement rounds each coordinate once; the chords are exact.
                let placed_roundoff = 256. * f64::EPSILON * magnitude;
                assert!((length - 30. * scale).abs() <= 1e-12 * scale + placed_roundoff, "{length}");
            }
        }

        // Cubic on one vertical line: z = 90t - 240t^2 + 160t^3 climbs to
        // 10 at t = 1/4, returns to 0 at t = 3/4 and ends at 10. Every sample
        // shares its XY, so a merge that ignores Z keeps only the start.
        let controls: Vec<_> = [0., 30., -20., 10.].iter()
            .map(|&z| Vector3::new(3.5, -7.25, z))
            .collect();
        let mut sp = Spline::from_control_points(3, controls.clone());
        sp.knots = clamped_knots(3, controls.len());
        let trace = trace_spline(&sp, |p| p).unwrap();
        assert_trace_parameters(&trace);
        let pts = eval_spline_3d(&sp);
        assert!(pts.len() > 3, "{pts:?}");
        assert_eq!(pts.first(), controls.first());
        assert_eq!(pts.last(), controls.last());
        assert!(pts.iter().all(|p| p.x == 3.5 && p.y == -7.25));
        assert!(pts.windows(2).all(|w| w[0].z != w[1].z), "{pts:?}");
        let top = pts[..pts.len() / 2].iter().map(|p| p.z).fold(f64::MIN, f64::max);
        let valley = pts[pts.len() / 4..].iter().map(|p| p.z).fold(f64::MAX, f64::min);
        assert!((top - 10.).abs() < 1e-4 && valley.abs() < 1e-4, "{top} {valley}");
        assert!((polyline_len_3d(&pts) - 30.).abs() < 1e-4);
        // The XY projection keeps the riser's Z in its control net.
        let (_, nets) = trace_spline_xy_with_controls(&sp, |p| p).unwrap();
        assert_eq!(nets[0].iter().map(|c| c[2]).collect::<Vec<_>>(), [0., 30., -20., 10.]);
    }

    /// Counter-examples: Z only separates samples by more than its own
    /// roundoff. A riser below the evaluation roundoff of its elevation is
    /// the same curve point, like the XY duplicates of #999.
    #[test]
    fn sub_roundoff_risers_still_merge() {
        let elevation = 1e6_f64;
        let lifted = elevation.next_up();
        let controls = vec![
            Vector3::new(0., 0., elevation),
            Vector3::new(0., 0., lifted),
            Vector3::new(10., 0., lifted),
        ];
        let mut sp = Spline::from_control_points(1, controls.clone());
        sp.knots = clamped_knots(1, controls.len());
        let trace = trace_spline(&sp, |p| p).unwrap();
        assert_trace_parameters(&trace);
        assert_eq!(trace.parts[0].points, [controls[0], controls[2]]);
        // One ulp is far above the roundoff of a riser near the origin.
        let near = vec![
            Vector3::new(0., 0., 0.),
            Vector3::new(0., 0., f64::EPSILON),
            Vector3::new(10., 0., f64::EPSILON),
        ];
        let mut sp = Spline::from_control_points(1, near.clone());
        sp.knots = clamped_knots(1, near.len());
        assert_eq!(eval_spline_3d(&sp), near);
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
            let map = &part.parameters;
            assert_eq!(map.ends.len() + 1, part.points.len());
            assert_eq!(map.spans.len(), 3);
            assert_eq!(map.spans[1].domain, [a, b]);
            let k = map.spans[1].first_chord;
            let cut = map.interval(k, [0.75, 0.25]).unwrap();
            assert_eq!(cut.span, 4);
            assert!(cut.local[0] > cut.local[1] && cut.interpolated && cut.projected);
            assert!(map.interval(map.ends.len(), [0., 1.]).is_none());
            assert!(map.interval(0, [0., f64::NAN]).is_none());
            if let Some(old) = prev {
                assert_eq!(part.points, old);
            }
            prev = Some(part.points.clone());
        }
    }

    #[test]
    fn projected_cubic_keeps_one_exact_terminal_sample() {
        // Final placed Bezier span of canteen.dwg 9FB15.
        let controls = [
            (27137.332817198298, 16266.887661699093),
            (27126.65744349245, 16231.863783933384),
            (27125.65248864953, 16193.498502687193),
            (27122.05758512983, 16171.749391401465),
        ].map(|(x, y)| Vector3::new(x, y, 0.));
        for mut points in [controls, controls.map(|p| p - controls[0])] {
            for _ in 0..2 {
                let sp = Spline::from_control_points(3, points.to_vec());
                let trace = trace_spline(&sp, |p| p).unwrap();
                let part = &trace.parts[0];
                let map = &part.parameters;
                let k = map.ends.len() - 1;
                assert_eq!(part.points.first(), points.first());
                assert_eq!(part.points.last(), points.last());
                assert!(!map.projected[k]);
                assert_eq!(map.ends[k], 1.);
                assert!(map.ends.windows(2).all(|pair| pair[0] < pair[1]));
                assert_eq!(map.ends.len() + 1, part.points.len());
                assert_eq!(map.ends.len(), map.projected.len());
                points.reverse();
            }
        }
    }

    #[test]
    fn translated_short_returning_spline_length() {
        // Public canteen A4930. Preserve the placed coordinates exactly.
        let x = 37378.081822394626;
        let sp = Spline::from_control_points(
            3,
            [12778.04727561542, 12778.047272886659, 12778.047272887197, 12778.04727561542]
                .map(|y| Vector3::new(x, y, 0.)).to_vec(),
        );
        let world = trace_spline(&sp, |p| p).unwrap();
        let local = trace_spline(&sp, |p| p - sp.control_points[0]).unwrap();
        let a = world.parts[0].length_xy;
        let b = local.parts[0].length_xy;
        eprintln!("A4930 world={a:e} local={b:e}");
        assert!((a - b).abs() < b * 1e-9);
        for swap in [false, true] {
            let place = |p: Vector3| if swap { Vector3::new(p.y, p.x, 0.) } else { p };
            let (projected, _) = trace_spline_xy_with_controls(&sp, place).unwrap();
            let ordinary = trace_spline(&sp, place).unwrap();
            for trace in [projected, ordinary] {
                let part = &trace.parts[0];
                assert!(part.points.len() > 2);
                assert_eq!(part.points.len(), part.parameters.ends.len() + 1);
                for p in &part.points {
                    assert_eq!(if swap { p.y } else { p.x }, x);
                }
            }
        }
    }

    #[test]
    fn metric_only_preserves_lengths_without_a_second_contour() {
        use crate::transform::Mat4;
        let pts = vec![Vector3::ZERO, Vector3::new(3., -2., 1.), Vector3::new(2., 1., 3.)];
        let fit = Spline::from_fit_points(pts.clone());
        let mut rational = Spline::from_control_points(2, pts);
        rational.weights = vec![1., 0.5, 1.];
        let m = Mat4::translation(2_f64.powi(40), -7., 3.).mul(&Mat4::scale(-2., 3., 4.));
        for sp in [&fit, &rational] {
            let (expected, net) = trace_spline_xy_with_controls(sp, |p| m.transform_vector(p)).unwrap();
            let (mut placed, controls) = trace_placed_spline(sp, m).unwrap();
            let (world, original) = trace_spline_xy_with_controls(sp, |p| m.transform_point(p)).unwrap();
            assert_eq!(controls, original);
            let a = &placed.parts[0];
            assert_eq!(a.points, world.parts[0].points);
            assert_eq!(a.parameters.ends, world.parts[0].parameters.ends);
            assert_eq!(a.length_xy, expected.parts[0].length_xy);
            assert_eq!(a.parameters.metric_controls.as_deref(), Some(net[0].as_slice()));
            let sink = SplineTrace {
                controls: Some(Vec::new()), project_xy: true, metric_only: true,
                ..Default::default()
            };
            let local = trace_spline_into(sp, |p| m.transform_vector(p), sink).unwrap();
            assert_eq!(local.point_count, 0);
            assert!(local.parts[0].parameters.spans.is_empty());
            assert_eq!(attach_metrics(&mut placed, &controls, Err("spline_work_budget")),
                       Err("spline_work_budget"));
            assert_eq!(placed.parts[0].points, world.parts[0].points);
        }
    }

    #[test]
    fn combined_trace_preserves_projected_samples_and_spatial_controls() {
        let mut sp = Spline::from_control_points(2, vec![
            Vector3::new(1., 0., 7.),
            Vector3::new(1., 1., -5.),
            Vector3::new(0., 1., 3.),
        ]);
        let mut fit = Spline::new();
        fit.fit_points = sp.control_points.clone();
        let long = Spline::from_control_points(3, (0..70)
            .map(|i| Vector3::new(i as f64, (i % 3) as f64, (i % 5) as f64)).collect());
        let mut weighted = sp.clone();
        weighted.weights = vec![1., 0.5, 1.];
        let place = |p: Vector3| Vector3::new(-2. * p.y + p.z, p.x + 8., p.z - 2.);
        for s in [&sp, &fit, &weighted, &long] {
            let expected = trace_spline(s, |p| {
                let q = place(p);
                Vector3::new(q.x, q.y, 0.)
            }).unwrap();
            let (trace, controls) = trace_spline_xy_with_controls(s, place).unwrap();
            assert_eq!(controls, spline_controls(s, place).unwrap());
            assert_eq!(trace.parts.len(), expected.parts.len());
            for (a, b) in trace.parts.iter().zip(&expected.parts) {
                assert_eq!(a.points, b.points);
                assert_eq!(a.parameters.ends, b.parameters.ends);
                assert_eq!(a.parameters.projected, b.parameters.projected);
                assert_eq!(a.length_xy.to_bits(), b.length_xy.to_bits());
            }
        }
        sp.weights = vec![1., 0., 1.];
        assert_eq!(trace_spline_xy_with_controls(&sp, place).unwrap_err(), "spline_invalid_weights");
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
        for (i, &t) in part.parameters.ends.iter().enumerate() {
            let cross = 2. * (1. - t) * t * sp.weights[1];
            let x = (1. - t).powi(2);
            let w = x + cross + t * t;
            assert!((part.points[i + 1].x - (x + cross) / w).abs() < 1e-12);
            assert!(!part.parameters.projected[i]);
        }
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
        let place = |p: Vector3| Vector3::new(p.x, p.y, p.x + 1.);
        let (combined, controls) = trace_spline_xy_with_controls(&sp, place).unwrap();
        assert_eq!(controls, spline_controls(&sp, place).unwrap());
        assert_eq!(controls.len(), 2);
        assert_eq!(combined.parts.len(), 2);
        for (i, part) in trace.parts.iter().enumerate() {
            assert_eq!(combined.parts[i].parameters.part_index, i);
            assert_eq!(combined.parts[i].points, part.points);
            assert_eq!(combined.parts[i].length_xy, part.length_xy);
            let span = part.parameters.interval(0, [1., 0.]).unwrap();
            assert_eq!(span.span, 1 + 2 * i);
            assert_eq!(span.parameters, [i as f64 + 1., i as f64]);
            assert!(!span.interpolated && !span.projected);
        }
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
        let map = &trace.parts[0].parameters;
        assert_eq!(map.basis, SplineBasis::PeriodicKnots);
        for span in &map.spans {
            assert_eq!(
                span.domain,
                [sp.knots[span.index], sp.knots[span.index + 1]]
            );
        }
        let mut fit = Spline::from_fit_points(sp.control_points);
        let plain = trace_spline(&fit, |p| p).unwrap();
        assert_eq!(plain.parts[0].parameters.basis, SplineBasis::FitChord);
        assert_eq!(plain.parts[0].parameters.spans[2].domain, [2., 3.]);
        fit.begin_tangent = Vector3::new(0., 1., 0.);
        fit.end_tangent = Vector3::new(-1., 0., 0.);
        let clamped = trace_spline(&fit, |p| p).unwrap();
        assert_ne!(plain.parts[0].length_xy, clamped.parts[0].length_xy);
    }

    /// SPLINE 434 of the public ACadSharp sample `sample_AC1027.dwg` stores two fit points, uniform
    /// knots and the derivatives at both ends. The control points are those of AutoCAD's own DXF.
    #[test]
    fn two_fit_points_follow_their_end_tangents_like_autocad() {
        let near = |a: Vector3, b: Vector3| (a - b).length() < 1e-9;
        let mut sp = Spline::from_fit_points(vec![
            Vector3::new(250.45879078322412, 17.426024184844767, 0.),
            Vector3::new(259.2245511100041, 27.28750455247221, 0.),
        ]);
        assert_eq!(trace_spline(&sp, |p| p).unwrap().parts[0].parameters.basis, SplineBasis::FitLine);
        sp.knot_parameterization = 2;
        sp.begin_tangent = Vector3::new(12.764940978905884, 32.4868715404406, 0.);
        sp.end_tangent = Vector3::new(-0.4902389308192596, 29.35314911115819, 0.);
        let expected = [
            sp.fit_points[0],
            Vector3::new(254.7137711095261, 28.25498136499163, 0.),
            Vector3::new(259.3879640869438, 17.50312151541948, 0.),
            sp.fit_points[1],
        ];
        let net = |sp: &Spline| -> Vec<Vector3> {
            let net = spline_controls(sp, |p| p).unwrap();
            net[0].iter().map(|c| Vector3::new(c[0], c[1], c[2])).collect()
        };
        assert!(net(&sp).iter().zip(expected).all(|(&a, b)| near(a, b)), "{:?}", net(&sp));
        let part = &trace_spline(&sp, |p| p).unwrap().parts[0];
        assert_eq!(part.parameters.basis, SplineBasis::FitUniform);
        assert_eq!(part.parameters.fit_boundary, Some([FitBoundary::Derivative; 2]));
        // Scaling the drawing scales the stored derivative with it.
        let mut large = sp.clone();
        large.fit_points.iter_mut().for_each(|p| *p = *p * 10.);
        large.begin_tangent = sp.begin_tangent * 10.;
        large.end_tangent = sp.end_tangent * 10.;
        assert!(net(&large).iter().zip(expected).all(|(&a, b)| near(a, b * 10.)));
        // With chord-length knots only the direction of a tangent counts.
        sp.knot_parameterization = 0;
        let chord = (sp.fit_points[1] - sp.fit_points[0]).length();
        let expected = sp.fit_points[0] + sp.begin_tangent.normalize() * (chord / 3.);
        assert!(near(net(&sp)[1], expected), "{:?}", net(&sp));
    }

    /// #1858: only an open, natural two-point fit is compared as its degree-elevated cubic.
    #[test]
    fn comparison_elevates_only_an_open_natural_two_point_fit() {
        let (a, b) = (Vector3::new(1e6, 2., 0.5), Vector3::new(1e6 + 9., -4., 2.));
        let xyz = |c: &[f64; 4]| Vector3::new(c[0], c[1], c[2]);
        let line = Spline::from_fit_points(vec![a, b]);
        let elevated = spline_comparison(&line, |p| p).unwrap();
        assert!(elevated.elevated_fit_line, "{elevated:?}");
        // The same segment as the clamped cubic a writer materializes from the fit.
        let cubic = fit_cubic_to_clamped_nurbs(&line.fit_points, false, None, None, 0).unwrap();
        let [part] = elevated.controls.as_slice() else { panic!("{:?}", elevated.controls) };
        assert_eq!(part.len(), cubic.control_points.len());
        for (got, want) in part.iter().zip(&cubic.control_points) {
            assert!((xyz(got) - *want).length() < 1e-9, "{got:?} vs {want:?}");
            assert_eq!(got[3], 1.);
        }
        // A repeated end point is cleaned away before the fit, as in the writer.
        let repeated = Spline::from_fit_points(vec![a, b, b]);
        assert_eq!(spline_comparison(&repeated, |p| p).unwrap().controls, elevated.controls);
        // A stored tangent too short to give a direction is a natural end for the trace too.
        let mut vanishing = line.clone();
        vanishing.begin_tangent = Vector3::new(1e-12, 0., 0.);
        assert!(spline_comparison(&vanishing, |p| p).unwrap().elevated_fit_line);

        let keeps_its_net = |sp: &Spline| {
            let net = spline_comparison(sp, |p| p).unwrap();
            assert!(!net.elevated_fit_line);
            assert_eq!(net.controls, spline_controls(sp, |p| p).unwrap());
            net.controls
        };
        // End tangents bend the segment: its own cubic, never the elevated line.
        for (begin, end) in [(true, false), (false, true), (true, true)] {
            let mut tangent = line.clone();
            if begin {
                tangent.begin_tangent = Vector3::new(0., 1., 0.);
            }
            if end {
                tangent.end_tangent = Vector3::new(0., 1., 0.);
            }
            assert_ne!(keeps_its_net(&tangent), elevated.controls);
        }
        // Closed, periodic or another degree keep the two-point linear span.
        let mut closed = line.clone();
        closed.flags.closed = true;
        let mut periodic = line.clone();
        periodic.flags.periodic = true;
        let mut quadratic = line.clone();
        quadratic.degree = 2;
        for sp in [&closed, &periodic, &quadratic] {
            assert_eq!(keeps_its_net(sp)[0].len(), 2);
        }
        // More fit points, or stored controls, are never a fit line.
        let mid = a + (b - a) * 0.5;
        assert_eq!(keeps_its_net(&Spline::from_fit_points(vec![a, mid, b])).len(), 1);
        let mut stored = Spline::from_control_points(1, vec![a, b]);
        stored.knots = vec![0., 0., 1., 1.];
        keeps_its_net(&stored);
        // Coincident fit points are rejected before any comparison.
        assert!(spline_comparison(&Spline::from_fit_points(vec![a, a]), |p| p).is_err());
    }

    #[test]
    fn fit_xyz_matches_independent_cubic_interpolation() {
        let mut pts = vec![
            Vector3::new(0., 1., 2.),
            Vector3::new(1., 3., -2.),
            Vector3::new(2., -2., 4.),
            Vector3::new(7., 0., 1.),
        ];
        let mut h = vec![21_f64.sqrt(), 62_f64.sqrt(), 38_f64.sqrt()];
        // SciPy CubicSpline evaluated at the chord-length breaks, derivative order 2.
        let check = |got: &[Vector3], expected: &[[f64; 3]]| {
            assert_eq!(got.len(), expected.len());
            for (v, ref_xyz) in got.iter().zip(expected) {
                for (x, target) in [v.x, v.y, v.z].iter().zip(ref_xyz) {
                    assert!((x - target).abs() < 1e-13, "{v:?} vs {ref_xyz:?}");
                }
            }
        };
        let end = Some(Vector3::new(0., 0.6, 0.8));
        let open = solve_clamped_or_natural_second_derivs_3d(&h, &pts, None, end);
        check(
            &open,
            &[
                [0., 0., 0.],
                [-0.116212267543625, -0.355807629851278, 0.596694292348735],
                [0.298184749487900, 0.309331219573561, -0.642152100781326],
                [-0.543829216849213, -0.020561788593513, 0.947249566367651],
            ],
        );
        let mut sp = Spline::from_fit_points(pts.clone());
        sp.flags.closed = true;
        let implicit = spline_controls(&sp, |p| p).unwrap();
        assert_eq!(sp.fit_points, pts);
        pts.push(pts[0]);
        h.push(51_f64.sqrt());
        sp.fit_points = pts.clone();
        sp.fit_points.insert(1, pts[1]);
        assert_eq!(implicit, spline_controls(&sp, |p| p).unwrap());
        let periodic = solve_periodic_second_derivs_3d(&h, &pts);
        assert_eq!(periodic[0], periodic[4]);
        check(
            &periodic[..4],
            &[
                [0.544324545441726, 0.211480091949920, -0.510733782053923],
                [-0.232713326935169, -0.410764335142563, 0.658371539177962],
                [0.350001046701106, 0.360134071353221, -0.540056615199932],
                [-0.631024499567962, -0.181753785270131, 0.403456413892848],
            ],
        );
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

    #[test]
    fn hatch_spline_edge_checked_surfaces_degree_error() {
        // a rejected HATCH spline edge must report why, not just vanish.
        let edge = |degree: i32| {
            let d = degree as usize;
            let n = d + 2;
            let mut knots = vec![0.0; d + 1];
            knots.push(0.5);
            knots.extend(std::iter::repeat(1.0).take(d + 1));
            acadrust::entities::hatch::SplineEdge {
                degree,
                rational: false,
                periodic: false,
                knots,
                control_points: (0..n).map(|i| Vector3::new(i as f64, (i % 2) as f64, 1.0)).collect(),
                fit_points: Vec::new(),
                start_tangent: acadrust::types::Vector2::new(0.0, 0.0),
                end_tangent: acadrust::types::Vector2::new(0.0, 0.0),
            }
        };
        let ok = eval_hatch_spline_edge_2d_checked(&edge(3)).expect("degree 3 evaluates");
        assert!(ok.len() >= 2);
        assert_eq!(eval_hatch_spline_edge_2d(&edge(3)), ok);
        assert_eq!(
            eval_hatch_spline_edge_2d_checked(&edge(17)).unwrap_err(),
            "spline_degree_exceeds_limit"
        );
        assert!(eval_hatch_spline_edge_2d(&edge(17)).is_empty());
    }
}
