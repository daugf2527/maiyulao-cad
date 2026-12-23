//! Native curve and solid fill constructors.
use super::{entities::point, schema::Point};
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge},
        Ellipse, Hatch, Spline,
    },
    EntityType, Vector2, Vector3,
};
use geo::{LineString, Polygon, Validation};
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
    Ok(EntityType::Ellipse(el))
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
    Ok(EntityType::Spline(sp))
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
    if !(1..=10).contains(&degree)
        || points.len() <= degree as usize
        || points.len() > 4096
        || (!spec.closed
            && !spec.periodic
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
    Ok(EntityType::Spline(sp))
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

fn normalize_hatch_ring(raw: Vec<Point>) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::with_capacity(raw.len());
    for pt in raw {
        if out.last().copied() != Some(pt) {
            out.push(pt);
        }
    }
    while out.len() >= 2 && out.first() == out.last() {
        out.pop();
    }
    out
}

pub(super) fn hatch(points: Vec<Point>, holes: Vec<Vec<Point>>) -> Result<EntityType, String> {
    let points = normalize_hatch_ring(points);
    let holes: Vec<Vec<Point>> = holes.into_iter().map(normalize_hatch_ring).collect();
    if holes.len() > 256
        || points.len() + holes.iter().map(Vec::len).sum::<usize>() > 4096
        || std::iter::once(&points)
            .chain(&holes)
            .any(|r| r.len() < 3)
    {
        return Err("invalid hatch ring or too many vertices".into());
    }
    let polygon = Polygon::new(
        LineString::from(points.clone()),
        holes.iter().cloned().map(LineString::from).collect(),
    );
    if !polygon.is_valid() {
        return Err("invalid hatch polygon or hole".into());
    }
    let mut hatch = Hatch::solid();
    for (i, ring) in std::iter::once(points).chain(holes).enumerate() {
        let mut flags = BoundaryPathFlags::POLYLINE;
        flags.set_external(i == 0);
        let mut path = BoundaryPath::with_flags(flags);
        path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            ring.into_iter().map(|[x, y]| Vector2::new(x, y)).collect(),
            true,
        )));
        hatch.add_path(path);
    }
    Ok(EntityType::Hatch(Box::new(hatch)))
}
