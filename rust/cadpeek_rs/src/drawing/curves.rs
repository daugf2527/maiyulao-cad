//! Native curve and solid fill constructors.
use super::{
    entities::point,
    schema::{HatchEdgeSpec, Point},
};
use acadrust::{
    entities::{
        hatch::{
            BoundaryEdge, BoundaryPath, BoundaryPathFlags, CircularArcEdge, EllipticArcEdge,
            LineEdge, PolylineEdge, SplineEdge,
        },
        Ellipse, Hatch, Spline,
    },
    EntityType, Vector2, Vector3,
};
use geo::{LineString, Polygon, Validation};
use serde::Deserialize;
use serde_json::Value;
use std::f64::consts::TAU;

pub(super) struct SplineSpec {
    pub(super) degree: Option<i32>,
    pub(super) control_points: Option<Vec<Point>>,
    pub(super) knots: Option<Vec<f64>>,
    pub(super) weights: Option<Vec<f64>>,
    pub(super) fit_points: Option<Vec<Point>>,
    pub(super) start_tangent: Option<Point>,
    pub(super) end_tangent: Option<Point>,
    pub(super) parameterization: Option<String>,
    pub(super) closed: bool,
    pub(super) periodic: bool,
}

fn geom_angle_to_eccentric_param(deg: f64, ratio: f64) -> f64 {
    let rad = deg.to_radians();
    let base = (rad.sin() / ratio).atan2(rad.cos());
    let turns = (rad / TAU).floor();
    let mut param = base + turns * TAU;
    while param < rad - std::f64::consts::PI {
        param += TAU;
    }
    while param > rad + std::f64::consts::PI {
        param -= TAU;
    }
    param
}

pub(super) struct EllipseSpec {
    pub(super) center: Point,
    pub(super) axis: Point,
    pub(super) ratio: f64,
    pub(super) start_angle_deg: Option<f64>,
    pub(super) end_angle_deg: Option<f64>,
    pub(super) start_parameter: Option<f64>,
    pub(super) end_parameter: Option<f64>,
}

pub(super) fn ellipse(spec: EllipseSpec) -> Result<EntityType, String> {
    let EllipseSpec {
        center,
        axis,
        ratio,
        start_angle_deg,
        end_angle_deg,
        start_parameter,
        end_parameter,
    } = spec;
    let radius = axis[0].hypot(axis[1]);
    if !radius.is_finite() || radius * ratio <= 0. || ratio > 1. {
        return Err("ellipse needs nonzero semi-major vector and 0 < ratio <= 1".into());
    }
    let has_deg = start_angle_deg.is_some() || end_angle_deg.is_some();
    let has_rad = start_parameter.is_some() || end_parameter.is_some();
    if has_deg && has_rad {
        return Err(
            "COACH_AMBIGUOUS_ELLIPSE_ANGLE: pass either start_angle_deg/end_angle_deg or start_parameter/end_parameter, not both"
                .into(),
        );
    }
    let mut el = Ellipse::from_center_axes(point(center), point(axis), ratio);
    if has_deg {
        let (Some(s_deg), Some(e_deg)) = (start_angle_deg, end_angle_deg) else {
            return Err("ellipse requires both start_angle_deg and end_angle_deg".into());
        };
        if !s_deg.is_finite() || !e_deg.is_finite() {
            return Err("ellipse angles must be finite".into());
        }
        let sweep = e_deg - s_deg;
        if !(sweep > 0. && sweep <= 360.) {
            return Err("ellipse sweep (end_angle_deg - start_angle_deg) must be in (0, 360]".into());
        }
        if sweep >= 360. - 1e-12 {
            el.start_parameter = 0.0;
            el.end_parameter = TAU;
        } else {
            let t0 = geom_angle_to_eccentric_param(s_deg, ratio).rem_euclid(TAU);
            let mut t1 = geom_angle_to_eccentric_param(e_deg, ratio).rem_euclid(TAU);
            if t1 <= t0 {
                t1 += TAU;
            }
            el.start_parameter = t0;
            el.end_parameter = t1;
        }
    } else if has_rad {
        let (Some(s_rad), Some(e_rad)) = (start_parameter, end_parameter) else {
            return Err("ellipse requires both start_parameter and end_parameter".into());
        };
        if !s_rad.is_finite() || !e_rad.is_finite() || e_rad <= s_rad || (e_rad - s_rad) > TAU + 1e-12 {
            return Err("ellipse parameters must be finite with 0 < end - start <= 2*pi".into());
        }
        el.start_parameter = s_rad;
        el.end_parameter = e_rad.min(s_rad + TAU);
    }
    Ok(EntityType::Ellipse(Box::new(el)))
}

fn parse_parameterization(raw: Option<&str>) -> Result<i32, String> {
    match raw.unwrap_or("chord").trim().to_ascii_lowercase().as_str() {
        "chord" => Ok(0),
        "sqrt" | "centripetal" | "squareroot" => Ok(1),
        "uniform" => Ok(2),
        other => Err(format!(
            "unsupported spline parameterization '{other}'; expected chord, centripetal, or uniform"
        )),
    }
}

fn spline_from_fit_points(spec: SplineSpec) -> Result<EntityType, String> {
    if spec.knots.is_some() || spec.weights.is_some() {
        return Err("spline fit_points mode does not accept knots or weights".into());
    }
    if spec.degree.is_some_and(|d| d != 3) {
        return Err("spline fit_points mode produces degree-3 C2 cubic splines".into());
    }
    let raw_pts = spec
        .fit_points
        .ok_or_else(|| "missing fit_points".to_owned())?;
    if raw_pts.len() > 4096 {
        return Err("spline fit_points exceeds max 4096".into());
    }
    let pts3: Vec<Vector3> = raw_pts.into_iter().map(point).collect();
    let param_code = parse_parameterization(spec.parameterization.as_deref())?;
    let start_t = spec.start_tangent.map(point);
    let end_t = spec.end_tangent.map(point);
    let nurbs = cad_kernel::curves::fit_cubic_to_clamped_nurbs(
        &pts3,
        spec.closed,
        start_t,
        end_t,
        param_code,
    )
    .map_err(|code| format!("invalid spline fit_points ({code})"))?;
    // Materialize strictly as Scenario 1 clamped NURBS (empty fit_points) so DWG/DXF share
    // identical bytes and avoid acadrust#234 closed/periodic fit-point writeback loss.
    let mut sp = Spline::from_control_points(3, nurbs.control_points);
    sp.knots = nurbs.knots;
    sp.fit_points.clear();
    sp.flags.closed = nurbs.closed;
    sp.flags.periodic = false;
    sp.flags.planar = true;
    sp.normal = Vector3::UNIT_Z;
    sp.knot_parameterization = param_code;
    sp.dwg_scenario = Some(1);
    Ok(EntityType::Spline(Box::new(sp)))
}

fn spline_from_control_points(spec: SplineSpec) -> Result<EntityType, String> {
    if spec.start_tangent.is_some() || spec.end_tangent.is_some() || spec.parameterization.is_some()
    {
        return Err(
            "spline control_points mode does not accept start_tangent, end_tangent, or parameterization"
                .into(),
        );
    }
    let degree = spec.degree.unwrap_or(3);
    let points = spec
        .control_points
        .ok_or_else(|| "spline requires control_points or fit_points".to_owned())?;
    let all_coincident = points.windows(2).all(|p| p[0] == p[1]);
    if !(1..=10).contains(&degree)
        || points.len() <= degree as usize
        || points.len() > 4096
        || all_coincident
        || (!spec.closed
            && !spec.periodic
            && spec.knots.is_none()
            && points.windows(2).any(|p| p[0] == p[1]))
    {
        return Err(
            "spline needs degree 1..10 and degree+1..4096 control points without consecutive duplicates"
                .into(),
        );
    }
    let pts3: Vec<Vector3> = points.into_iter().map(point).collect();
    let mut sp = Spline::from_control_points(degree, pts3);
    if let Some(knots) = spec.knots {
        let expected = sp.control_points.len() + (degree as usize) + 1;
        if knots.len() != expected
            || knots.iter().any(|k| !k.is_finite())
            || knots.windows(2).any(|w| w[1] < w[0])
        {
            return Err(format!(
                "spline knots must be non-decreasing finite values of length {expected}"
            ));
        }
        sp.knots = knots;
    }
    if let Some(weights) = spec.weights {
        if weights.len() != sp.control_points.len()
            || weights.iter().any(|&w| !w.is_finite() || w <= 0.0)
        {
            return Err(
                "spline weights must be strictly positive finite values matching control_points length"
                    .into(),
            );
        }
        sp.weights = weights;
        sp.flags.rational = true;
    }
    sp.flags.closed = spec.closed;
    sp.flags.periodic = spec.periodic;
    sp.flags.planar = true;
    sp.normal = Vector3::UNIT_Z;
    sp.dwg_scenario = Some(1);
    Ok(EntityType::Spline(Box::new(sp)))
}

pub(super) fn spline(spec: SplineSpec) -> Result<EntityType, String> {
    match (spec.control_points.is_some(), spec.fit_points.is_some()) {
        (true, true) => {
            Err("spline accepts either control_points or fit_points, not both".into())
        }
        (false, true) => spline_from_fit_points(spec),
        (true, false) => spline_from_control_points(spec),
        (false, false) => Err("spline requires either control_points or fit_points".into()),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct HatchSpec {
    pub(super) points: Option<Vec<Point>>,
    pub(super) bulges: Option<Vec<f64>>,
    pub(super) holes: Vec<Vec<Point>>,
    pub(super) hole_bulges: Option<Vec<Vec<f64>>>,
    pub(super) edges: Option<Vec<HatchEdgeSpec>>,
    pub(super) hole_edges: Vec<Vec<HatchEdgeSpec>>,
}

fn normalize_ring_with_bulges(
    raw_pts: Vec<Point>,
    raw_bulges: Option<Vec<f64>>,
) -> Result<(Vec<Point>, Vec<f64>), String> {
    let bulges = match raw_bulges {
        Some(bs) => {
            if bs.len() != raw_pts.len() || bs.iter().any(|b| !b.is_finite()) {
                return Err("hatch bulges must be finite and match ring vertex count".into());
            }
            bs
        }
        None => vec![0.0; raw_pts.len()],
    };
    let mut out_pts: Vec<Point> = Vec::with_capacity(raw_pts.len());
    let mut out_b: Vec<f64> = Vec::with_capacity(raw_pts.len());
    for (pt, b) in raw_pts.into_iter().zip(bulges) {
        if !pt[0].is_finite() || !pt[1].is_finite() {
            return Err("hatch ring coordinates must be finite".into());
        }
        if out_pts.last().copied() != Some(pt) {
            out_pts.push(pt);
            out_b.push(b);
        } else if let Some(prev) = out_b.last_mut() {
            *prev = b;
        }
    }
    while out_pts.len() >= 2 && out_pts.first() == out_pts.last() {
        out_pts.pop();
        out_b.pop();
    }
    Ok((out_pts, out_b))
}

fn build_boundary_edge(spec: HatchEdgeSpec) -> Result<BoundaryEdge, String> {
    match spec {
        HatchEdgeSpec::Line { from, to } => {
            if !from[0].is_finite() || !from[1].is_finite() || !to[0].is_finite() || !to[1].is_finite() || from == to {
                return Err("invalid hatch line edge".into());
            }
            Ok(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(from[0], from[1]),
                end: Vector2::new(to[0], to[1]),
            }))
        }
        HatchEdgeSpec::Arc { center, radius, start_deg, end_deg, ccw } => {
            if !radius.is_finite() || radius <= 0.0 || !start_deg.is_finite() || !end_deg.is_finite() {
                return Err("invalid hatch arc edge".into());
            }
            Ok(BoundaryEdge::CircularArc(CircularArcEdge {
                center: Vector2::new(center[0], center[1]),
                radius,
                start_angle: start_deg.to_radians(),
                end_angle: end_deg.to_radians(),
                counter_clockwise: ccw,
            }))
        }
        HatchEdgeSpec::Ellipse {
            center, major_axis, ratio, start_angle_deg, end_angle_deg, start_parameter, end_parameter, ccw,
        } => {
            let EntityType::Ellipse(el) = ellipse(EllipseSpec {
                center, axis: major_axis, ratio, start_angle_deg, end_angle_deg, start_parameter, end_parameter,
            })? else {
                return Err("internal ellipse edge conversion error".into());
            };
            Ok(BoundaryEdge::EllipticArc(EllipticArcEdge {
                center: Vector2::new(el.center.x, el.center.y),
                major_axis_endpoint: Vector2::new(el.major_axis.x, el.major_axis.y),
                minor_axis_ratio: el.minor_axis_ratio,
                start_angle: el.start_parameter,
                end_angle: el.end_parameter,
                counter_clockwise: ccw,
            }))
        }
        HatchEdgeSpec::Spline {
            degree, control_points, knots, weights, fit_points, start_tangent, end_tangent, parameterization, closed,
        } => {
            let EntityType::Spline(sp) = spline(SplineSpec {
                degree, control_points, knots, weights, fit_points, start_tangent, end_tangent, parameterization, closed, periodic: false,
            })? else {
                return Err("internal spline edge conversion error".into());
            };
            let rational = sp.flags.rational;
            let cps: Vec<Vector3> = sp
                .control_points
                .into_iter()
                .enumerate()
                .map(|(i, p)| Vector3::new(p.x, p.y, sp.weights.get(i).copied().unwrap_or(1.0)))
                .collect();
            Ok(BoundaryEdge::Spline(SplineEdge {
                degree: sp.degree,
                rational,
                periodic: sp.flags.periodic,
                knots: sp.knots,
                control_points: cps,
                fit_points: Vec::new(),
                start_tangent: Vector2::ZERO,
                end_tangent: Vector2::ZERO,
            }))
        }
    }
}

/// Whether [`hatch`] can build this boundary, written as the fields of a hatch entity.
pub(crate) fn accepts_hatch_boundary(boundary: &Value) -> bool {
    HatchSpec::deserialize(boundary).is_ok_and(|spec| hatch(spec).is_ok())
}

pub(crate) fn check_hatch_boundary(raw: &Value) -> Result<(), crate::CadError> {
    if super::session::is_deferred_raw(raw) {
        return Ok(());
    }
    let spec = HatchSpec::deserialize(raw).map_err(|e| crate::CadError::invalid_args(e.to_string()))?;
    hatch(spec).map(|_| ()).map_err(crate::CadError::invalid_args)
}

/// Most holes (`holes` / `hole_edges`) one `d.hatch` call takes.
const MAX_HATCH_HOLES: usize = 256;
/// Most ring vertices, or loop edges, one `d.hatch` call takes.
const MAX_HATCH_VERTICES: usize = 4096;

pub(super) fn hatch(spec: HatchSpec) -> Result<EntityType, String> {
    let mut hatch = Hatch::solid();
    match (spec.points, spec.edges) {
        (Some(_), Some(_)) => return Err("hatch accepts either points or edges, not both".into()),
        (None, None) => return Err("hatch requires either points or edges".into()),
        (Some(raw_pts), None) => {
            if !spec.hole_edges.is_empty() {
                return Err("use edges for hatch outer loop when hole_edges are provided".into());
            }
            let (outer_pts, outer_b) = normalize_ring_with_bulges(raw_pts, spec.bulges)?;
            let hb_vec = spec.hole_bulges.unwrap_or_default();
            if !hb_vec.is_empty() && hb_vec.len() != spec.holes.len() {
                return Err("hole_bulges length must match holes length".into());
            }
            let mut holes = Vec::with_capacity(spec.holes.len());
            for (i, h) in spec.holes.into_iter().enumerate() {
                holes.push(normalize_ring_with_bulges(h, hb_vec.get(i).cloned())?);
            }
            let total_verts = outer_pts.len() + holes.iter().map(|(p, _)| p.len()).sum::<usize>();
            let has_bulge = outer_b.iter().any(|&b| b != 0.0)
                || holes.iter().any(|(_, bs)| bs.iter().any(|&b| b != 0.0));
            if holes.len() > MAX_HATCH_HOLES || total_verts > MAX_HATCH_VERTICES {
                return Err(format!(
                    "hatch has {} holes and {total_verts} vertices (limits {MAX_HATCH_HOLES} and {MAX_HATCH_VERTICES})",
                    holes.len()
                ));
            }
            if has_bulge {
                super::hatch_loop::validate_bulged_rings(
                    std::iter::once((outer_pts.as_slice(), outer_b.as_slice()))
                        .chain(holes.iter().map(|(p, b)| (p.as_slice(), b.as_slice()))),
                )
                .map_err(|e| e.message().to_owned())?;
            } else {
                for (i, ring) in std::iter::once(&outer_pts)
                    .chain(holes.iter().map(|(p, _)| p))
                    .enumerate()
                {
                    if ring.len() < 3 {
                        return Err(format!(
                            "hatch ring[{i}] needs at least 3 vertices after removing duplicates"
                        ));
                    }
                }
                let polygon = Polygon::new(
                    LineString::from(outer_pts.clone()),
                    holes.iter().map(|(h, _)| LineString::from(h.clone())).collect(),
                );
                polygon.check_validation().map_err(|error| {
                    format!("invalid hatch polygon or hole: {error}")
                })?;
            }
            for (i, (ring, bs)) in std::iter::once((outer_pts, outer_b)).chain(holes).enumerate() {
                let mut flags = BoundaryPathFlags::POLYLINE;
                flags.set_external(i == 0);
                let mut path = BoundaryPath::with_flags(flags);
                let verts: Vec<Vector3> = ring
                    .into_iter()
                    .zip(bs)
                    .map(|([x, y], b)| Vector3::new(x, y, b))
                    .collect();
                path.add_edge(BoundaryEdge::Polyline(PolylineEdge {
                    vertices: verts,
                    is_closed: true,
                }));
                hatch.add_path(path);
            }
        }
        (None, Some(outer_edges)) => {
            if outer_edges.is_empty() || spec.hole_edges.len() > MAX_HATCH_HOLES || !spec.holes.is_empty() {
                return Err("invalid hatch edge boundary or mixed holes/hole_edges".into());
            }
            let total_edges = outer_edges.len() + spec.hole_edges.iter().map(Vec::len).sum::<usize>();
            if total_edges > MAX_HATCH_VERTICES {
                return Err(format!("hatch edge boundary exceeds {MAX_HATCH_VERTICES} edges"));
            }
            for (i, loop_edges) in std::iter::once(outer_edges).chain(spec.hole_edges).enumerate() {
                if loop_edges.is_empty() {
                    return Err("hatch edge loop must not be empty".into());
                }
                let mut flags = BoundaryPathFlags::DEFAULT;
                flags.set_external(i == 0);
                let mut path = BoundaryPath::with_flags(flags);
                for edge_spec in loop_edges {
                    path.add_edge(build_boundary_edge(edge_spec)?);
                }
                hatch.add_path(path);
            }
        }
    }
    Ok(EntityType::Hatch(Box::new(hatch)))
}
