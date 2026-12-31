//! Evaluate a bounded, already isolated XY partition. Never write the loop cache.
use super::*;
use curvo::prelude::{HasIntersection, Intersects, NurbsCurve2D};
use nalgebra::{Point2, Point3};
use serde_json::{json, Value};

#[path = "mixed_faces_report.rs"]
mod shadow;
pub use shadow::report;

#[cfg(feature = "polygonize-eval")]
#[path = "mixed_polygonize.rs"]
mod polygonize;

#[cfg(feature = "engine-eval")]
pub fn audit_page(scene: &NormalizedScene, offset: usize) -> Result<Value, String> {
    shadow::run(
        scene,
        &[],
        None,
        &line_faces::Options {
            offset,
            limit: 32,
            ..Default::default()
        },
        true,
    )
}

type Curve = NurbsCurve2D<f64>;
type P = Point2<f64>;
type Check<T> = Result<T, &'static str>;

struct Piece {
    row: usize,
    span: usize,
    curve: Curve,
    domain: [f64; 2],
    conic: Option<crate::transform::ProjectedArc>,
    cuts: Vec<(f64, P)>,
}

impl Piece {
    // A rational quadratic's knot is not the eccentric angle of its ellipse.
    fn parameter(&self, t: f64, p: P) -> Check<f64> {
        let [a, b] = self.domain;
        let Some(arc) = self.conic else {
            return Ok(a + (b - a) * t);
        };
        if self.curve.degree() == 1 {
            if t == 0. {
                return Ok(a);
            }
            if t == 1. {
                return Ok(b);
            }
            // Invert only the monotone branch that contains this line fraction.
            let (u, v) = projection_axis(arc);
            let phase = v.atan2(u);
            let value = (a - phase).cos() * (1. - t) + (b - phase).cos() * t;
            let alpha = value.clamp(-1., 1.).acos();
            let mid = (a + b) * 0.5;
            let mut angle = phase + alpha.copysign((mid - phase).sin());
            angle += TAU * ((mid - angle) / TAU).round();
            let q = arc.point(angle);
            let scale = u.hypot(v).max(arc.center.0.abs()).max(arc.center.1.abs());
            let on_line = self.curve.point_at(t);
            if !(a.min(b)..=a.max(b)).contains(&angle)
                || (on_line.x - q.0).hypot(on_line.y - q.1) > scale * 512. * f64::EPSILON
            {
                return Err("projected_angle_roundtrip");
            }
            return Ok(angle);
        }
        let x = p.x - arc.center.0;
        let y = p.y - arc.center.1;
        let angle = ((y * arc.u.0 - x * arc.u.1) / arc.det())
            .atan2((x * arc.v.1 - y * arc.v.0) / arc.det());
        let mid = (a + b) * 0.5;
        let angle = angle + std::f64::consts::TAU * ((mid - angle) / std::f64::consts::TAU).round();
        let q = arc.point(angle);
        if !(angle.is_finite()
            && (q.0 - p.x).hypot(q.1 - p.y) <= 1e-9 * self.scale()
            && ((angle - a) / (b - a)) >= -1e-9
            && ((angle - a) / (b - a)) <= 1. + 1e-9)
        {
            return Err("angle_roundtrip");
        }
        Ok(angle)
    }
    fn scale(&self) -> f64 {
        (self.curve.point_at(1.) - self.curve.point_at(0.)).norm()
    }
}

fn projection_axis(arc: crate::transform::ProjectedArc) -> (f64, f64) {
    if arc.u.0.hypot(arc.v.0) > arc.u.1.hypot(arc.v.1) {
        (arc.u.0, arc.v.0)
    } else {
        (arc.u.1, arc.v.1)
    }
}

// A vertical source plane can project to a line traversed more than once.
// Preserve both preimages at a fold and never treat a thin ellipse as a line.
fn projected_stations(arc: crate::transform::ProjectedArc) -> Check<Vec<f64>> {
    let (u, v) = projection_axis(arc);
    if u == 0. && v == 0. {
        return Err("point_projection");
    }
    let sign = arc.sweep.signum();
    let first = ((v.atan2(u) - arc.start) * sign).rem_euclid(PI);
    let mut angles = vec![arc.start];
    for dt in [first, first + PI, first + TAU] {
        if dt > 0. && dt < arc.sweep.abs() {
            let t = arc.start + sign * dt;
            // Retain the original parameter endpoint if its projection rounds
            // exactly to the extremum. Compare before adding the world origin.
            let scalar = |a: f64| u * a.cos() + v * a.sin();
            if scalar(t) != scalar(arc.start) && scalar(t) != scalar(arc.start + arc.sweep) {
                angles.push(t)
            } else if dt > PI * 0.5 && arc.sweep.abs() - dt > PI * 0.5 {
                angles.push(t)
            }
        }
    }
    angles.push(arc.start + arc.sweep);
    Ok(angles)
}

/// Replay a pair under measured parent/local settings without running the polygonizer.
#[cfg(feature = "engine-eval")]
pub fn audit_pair(
    scene: &NormalizedScene,
    rows: [usize; 2],
    offset: [f64; 2],
    tol: f64,
    eps: f64,
) -> Check<Value> {
    let [a, b] = rows;
    if a == b
        || a >= scene.entities.len()
        || b >= scene.entities.len()
        || scene.entities[a].space != scene.entities[b].space
        || !offset.into_iter().all(f64::is_finite)
        || ![tol, eps].into_iter().all(|x| x.is_finite() && x > 0.)
    {
        return Err("invalid_pair_probe");
    }
    let mut parts = pieces(&[&scene.entities[a], &scene.entities[b]], offset)?;
    intersections(&mut parts, tol, eps, &mut Vec::new()).map(Value::Array)
}

#[cfg(feature = "engine-eval")]
pub fn audit_interval(scene: &NormalizedScene, src: EdgeSource) -> Check<Value> {
    let [row, i] = src.chord;
    let e = scene.entities.get(row).ok_or("invalid_source_row")?;
    let points = e.points.windows(2).nth(i).ok_or("invalid_source_chord")?;
    if !src.interval.iter().all(|t| (0.0..=1.).contains(t))
        || src.interval[0] == src.interval[1] || points[0] == points[1] {
        return Err("invalid_source_interval");
    }
    Ok(json!({"chord":src.chord, "points":points,
        "interval":src.interval, "lift":shadow::walk_parameters(scene, &src)}))
}

#[cfg(feature = "engine-eval")]
pub fn audit_source(scene: &NormalizedScene, row: usize) -> Check<Value> {
    let e = scene.entities.get(row).ok_or("invalid_source_row")?;
    let mut source = shadow::source(e, row, e.source_z_bounds());
    source["spatial"] = json!(e.spatial.as_ref());
    Ok(source)
}

#[cfg(feature = "engine-eval")]
pub fn audit_group(scene: &NormalizedScene, rows: &[usize], detail: bool) -> Check<Value> {
    validate_rows(scene, rows)?;
    audit_rows(scene, rows, median_text_height_world(scene), detail, None)
}

#[cfg(feature = "engine-eval")]
fn validate_rows(scene: &NormalizedScene, rows: &[usize]) -> Check<()> {
    if rows.is_empty()
        || rows.iter().any(|&i| i >= scene.entities.len())
        || rows
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != rows.len()
        || rows
            .iter()
            .any(|&i| scene.entities[i].space != scene.entities[rows[0]].space)
    {
        return Err("invalid_group");
    }
    Ok(())
}

#[cfg(feature = "engine-eval")]
pub fn audit_partition<'a>(
    scene: &'a NormalizedScene,
    parent: &'a [usize],
) -> Check<impl Fn(&[usize]) -> Check<Value> + 'a> {
    validate_rows(scene, parent)?;
    let members = parent.iter().copied().collect::<std::collections::BTreeSet<_>>();
    let frame = PartitionFrame::new(parent.iter().map(|&i| &scene.entities[i]))?;
    let med = median_text_height_world(scene);
    Ok(move |rows: &[usize]| {
        validate_rows(scene, rows)?;
        if rows != parent && (rows.len() > 32 || rows.iter().any(|r| !members.contains(r))) {
            return Err("foreign_group");
        }
        audit_rows(scene, rows, med, true, Some(frame))
    })
}

#[cfg(feature = "engine-eval")]
fn audit_rows(
    scene: &NormalizedScene,
    rows: &[usize],
    med: f64,
    detail: bool,
    frame: Option<PartitionFrame>,
) -> Check<Value> {
    if rows.len() > 32 {
        shadow::regroup(scene, rows, med, detail, frame)
    } else {
        let bounds = shadow::heights(scene, rows);
        let mut out = shadow::side_by_side(scene, rows, &bounds, med, detail, frame)?;
        if detail {
            if let Some(geometry) = out.get_mut("geometry") {
                geometry["integrated"] = json!(geometry["faces"]
                    .as_array()
                    .ok_or("missing_faces")?
                    .iter()
                    .map(|f| (f["spline_sampled"] != true).then_some(&f["area"]))
                    .collect::<Vec<_>>());
            }
            out["sources"]=Value::Array(rows.iter().zip(bounds).map(|(&row, z_bounds)|{
                let e=&scene.entities[row];
                let controls=e.spline_map.as_ref().map(|m|m.spans.iter().map(|s|s.controls_xyw()).collect::<Vec<_>>());
                json!({"row":row,"type":e.etype,"handle":e.handle_hex,"path":e.insert_handle_path,
                "document":e.source_document_id,"z_bounds":z_bounds,"points":e.points,"arc":e.projected_arc.as_ref().map(|p|[p.center.0,p.center.1,p.u.0,p.u.1,p.v.0,p.v.1,p.start,p.sweep]),"spline":e.spline_map,"controls":controls,"spatial":e.spatial.as_ref()})
            }).collect());
        }
        Ok(out)
    }
}

fn pieces(entities: &[&SceneEntity], offset: [f64; 2]) -> Check<Vec<Piece>> {
    let mut out = vec![];
    for (row, e) in entities.iter().enumerate() {
        let mut push = |span, curve, domain, conic| {
            out.push(Piece {
                row,
                span,
                curve,
                domain,
                conic,
                cuts: vec![],
            });
        };
        match e.etype.as_str() {
            "LINE" => {
                let [a, b] = e.points.as_slice() else {
                    return Err("invalid_line");
                };
                let p = [a, b].map(|v| P::new(v[0] - offset[0], v[1] - offset[1]));
                if p[0] == p[1] {
                    return Err("collapsed_line");
                }
                push(0, Curve::polyline(&p, true), [0., 1.], None);
            }
            "ARC" | "ELLIPSE" => {
                let mut arc = *e.projected_arc.as_deref().ok_or("missing_conic")?;
                arc.center.0 -= offset[0];
                arc.center.1 -= offset[1];
                if !arc.sweep.is_finite()
                    || arc.sweep == 0.
                    || arc.sweep.abs() > std::f64::consts::TAU + 1e-10
                {
                    return Err("invalid_conic");
                }
                if arc.det() == 0. {
                    let angles = projected_stations(arc)?;
                    for (i, ab) in angles.windows(2).enumerate() {
                        let p = [ab[0], ab[1]].map(|t| {
                            let (x, y) = arc.point(t);
                            P::new(x, y)
                        });
                        if p[0] == p[1] {
                            return Err("unresolved_projected_span");
                        }
                        push(i, Curve::polyline(&p, true), [ab[0], ab[1]], Some(arc));
                    }
                    if out.len() > 256 {
                        return Err("span_limit");
                    }
                    continue;
                }
                let n = (arc.sweep.abs() / std::f64::consts::FRAC_PI_2).ceil() as usize;
                for i in 0..n {
                    let part = arc_sample_interval(arc, i, n);
                    let (a, b) = (part.start, part.start + part.sweep);
                    // Affine image of the homogeneous unit-circle control net.
                    let control = |t: f64, w: f64| {
                        let (s, c) = t.sin_cos();
                        Point3::new(
                            w * arc.center.0 + c * arc.u.0 + s * arc.v.0,
                            w * arc.center.1 + c * arc.u.1 + s * arc.v.1,
                            w,
                        )
                    };
                    let pts = vec![
                        control(a, 1.),
                        control((a + b) * 0.5, ((b - a) * 0.5).cos()),
                        control(b, 1.),
                    ];
                    let c = Curve::try_new(2, pts, vec![0., 0., 0., 1., 1., 1.])
                        .map_err(|_| "conic")?;
                    push(i, c, [a, b], Some(arc));
                }
            }
            "SPLINE" => {
                let map = e.spline_map.as_ref().ok_or("missing_spline")?;
                use crate::curves::SplineBasis;
                // Generated chord parameters describe the kernel's reconstructed
                // cubic spans. Never report them as knots from the source file.
                let fit = map.basis == SplineBasis::FitChord
                    && map.spans.len() == 2
                    && map.spans.iter().all(|s| {
                        s.with_controls_xyw(|net| net.len() == 4 && net.iter().all(|p| p[2] == 1.))
                            == Some(true)
                    });
                if map.basis != SplineBasis::Knots && !fit {
                    return Err("generated_spline_parameters");
                }
                if map.spans.is_empty() || map.spans.len() > 64 {
                    return Err("spline_span_count");
                }
                for span in &map.spans {
                    let c =
                        spline_nodes::curve(span, offset, [0., 1.]).ok_or("unsupported_spline")?;
                    push(span.index, c, span.domain, None);
                }
            }
            _ => return Err("unsupported_entity"),
        }
        if out.len() > 256 {
            return Err("span_limit");
        }
    }
    Ok(out)
}

// Dot the homogeneous Bezier controls with the line equation. Curvo's
// distance solver may miss an endpoint or return a cloud around a double root.
pub(super) fn line_curve(line: &Curve, curve: &Curve, eps: f64) -> Check<Vec<(f64, f64)>> {
    use kurbo::common::{solve_cubic, solve_itp, solve_quadratic};
    let a = line.point_at(0.);
    let d = line.point_at(1.) - a;
    let len = d.norm();
    if !len.is_finite() || len <= eps {
        return Err("collapsed_line");
    }
    let normal = nalgebra::Vector2::new(-d.y, d.x) / len;
    let mut distances = [0.; 4];
    let y = distances.get_mut(..curve.control_points().len()).ok_or("unsupported_degree")?;
    for (slot, p) in y.iter_mut().zip(curve.control_points_iter()) {
        let v = normal.x * (p.x - a.x * p.z) + normal.y * (p.y - a.y * p.z);
        *slot = if v.abs() <= eps * p.z { 0. } else { v };
    }
    if y.iter().all(|&v| v == 0.) {
        return Err("collinear_curve");
    }
    // Solve from the endpoint with smaller residual, so a double endpoint
    // root stays at zero instead of losing significant bits near one.
    let rev = y[0].abs() > y[y.len() - 1].abs();
    if rev {
        y.reverse()
    }
    let mut out = vec![];
    let mut accept = |t: f64| {
        if !t.is_finite() {
            return Err("invalid_root");
        }
        if !(0.0..=1.).contains(&t) {
            return Ok(());
        }
        let t = if rev { 1. - t } else { t };
        let p = curve.point_at(t);
        let u = (p - a).dot(&d) / d.norm_squared();
        if u >= -eps / len && u <= 1. + eps / len {
            let u = u.clamp(0., 1.);
            if (line.point_at(u) - p).norm() <= eps {
                out.push((u, t));
            }
        }
        Ok(())
    };
    // A translated, degree-elevated quadratic can acquire a tiny cubic
    // coefficient. With one strict Bernstein sign change and positive
    // weights the root is unique; bracket it on the actual placed curve.
    if y.len() == 4 && y.iter().all(|v| v.is_finite() && *v != 0.)
        && y.windows(2).filter(|p| p[0].is_sign_positive() != p[1].is_sign_positive()).count() == 1
        && curve.control_points().iter().all(|p| p.z.is_finite() && p.z > 0.)
    {
        let sign = y[3].signum();
        let f = |t| sign * normal.dot(&(curve.point_at(if rev { 1. - t } else { t }) - a));
        let (left, right) = (f(0.), f(1.));
        if left < 0. && right > 0. && left.is_finite() && right.is_finite() {
            accept(solve_itp(f, 0., 1., 4. * f64::EPSILON, 1, 0.2, left, right))?;
            return Ok(out);
        }
    }
    match &*y {
        &[a, b, c] => {
            let k = a - 2. * b + c;
            let t = (a - b) / k;
            // Collapse a rounded double root only at arithmetic noise.
            let noise = 16. * f64::EPSILON * len.max(a.abs()).max(b.abs()).max(c.abs());
            if (0.0..=1.).contains(&t) && (b - a).mul_add(t, a).abs() <= noise {
                accept(t)?;
            } else {
                solve_quadratic(a, 2. * (b - a), k).into_iter().try_for_each(&mut accept)?;
            }
        }
        &[a, b, c, d] => {
            let linear = 3. * (b - a);
            let quadratic = 3. * (a - 2. * b + c);
            let cubic = d - a + 3. * (b - c);
            // Degree elevation and placement can leave a roundoff-sized cubic
            // coefficient. Avoid dividing by it. On [0,1] its contribution is
            // bounded by its magnitude. Still check roots on the original curve.
            let noise = 8. * f64::EPSILON * (a.abs() + d.abs() + 3. * (b.abs() + c.abs()));
            if cubic.abs() <= noise.min(eps) {
                solve_quadratic(a, linear, quadratic).into_iter().try_for_each(&mut accept)?;
            } else {
                solve_cubic(a, linear, quadratic, cubic).into_iter().try_for_each(&mut accept)?;
            }
        }
        _ => return Err("unsupported_degree"),
    }
    if y[0] == 0. {
        accept(0.)?;
    }
    if y[y.len() - 1] == 0. {
        accept(1.)?;
    }
    Ok(out)
}

// Positive rational weights keep each conic in its control triangle.
// Opposite supporting half-planes certify that only the shared end can touch.
fn separated_ends(a: &Piece, b: &Piece, eps: f64) -> Option<(f64, f64)> {
    a.conic?;
    b.conic?;
    for u in [0., 1.] {
        let p = a.curve.point_at(u);
        let tangent = a.curve.tangent_at(u).normalize();
        for v in [0., 1.] {
            if (p - b.curve.point_at(v)).norm() > eps {
                continue;
            }
            let side = |c: &Curve, t: f64| {
                let d = tangent.perp(&(c.point_at(1. - t) - p));
                let m = tangent.perp(&(c.dehomogenized_control_points()[1] - p));
                (d.abs() > eps && m.abs() <= eps).then_some(d.signum())
            };
            if let (Some(x), Some(y)) = (side(&a.curve, u), side(&b.curve, v)) {
                if x != y {
                    return Some((u, v));
                }
            }
        }
    }
    None
}

fn intersections(
    parts: &mut [Piece],
    tol: f64,
    eps: f64,
    overlaps: &mut Vec<Value>,
) -> Check<Vec<Value>> {
    let mut hits = vec![];
    solve_intersections(parts, tol, eps, overlaps, Some(&mut hits))?;
    Ok(hits)
}

// Regrouping needs the same parameter and residual checks, but no cut lists
// or per-hit JSON. Keep collinear probes even for count-only callers.
fn solve_intersections(
    parts: &mut [Piece],
    tol: f64,
    eps: f64,
    overlaps: &mut Vec<Value>,
    mut hits: Option<&mut Vec<Value>>,
) -> Check<usize> {
    use rstar::Envelope;
    let mut pairs = 0;
    let mut count = 0;
    // Build positive-weight control hull bounds once, before mutating cuts.
    let mut boxes = Vec::with_capacity(parts.len());
    // A single span pair needs only rstar's envelope test.
    let mut index = (parts.len() > 2).then(RTree::new);
    let mut first = None;
    for (i, part) in parts.iter().enumerate() {
        let bounds = spline_nodes::control_bounds(&part.curve);
        let [x, y] = bounds.lower();
        let [w, h] = bounds.upper();
        if ![x, y, w, h].into_iter().all(crate::coord_is_valid) {
            return Err("invalid_controls");
        }
        boxes.push(AABB::from_corners([x - eps, y - eps], [w + eps, h + eps]));
        if let Some(tree) = &mut index {
            tree.insert(GeomWithData::new(
                Rectangle::from_corners([x, y], [w, h]),
                i,
            ));
        } else if i == 0 {
            first = Some(bounds);
        }
    }
    let env_budget = super::overlay_budget::has_custom_loop_budget()
        .then(super::overlay_budget::LoopWorkBudget::from_env);
    if env_budget.as_ref().is_some_and(|b| b.is_exceeded()) {
        return Err("loop_budget_exceeded");
    }
    let mut candidates = Vec::new();
    for j in 1..parts.len() {
        let (before, after) = parts.split_at_mut(j);
        let b = &mut after[0];
        candidates.clear();
        if let Some(tree) = &index {
            candidates.extend(tree.locate_in_envelope_intersecting(boxes[j])
                .map(|s| s.data).filter(|&i| i < j));
            candidates.sort_unstable();
        } else if first.as_ref().is_some_and(|a| a.intersects(&boxes[j])) {
            candidates.push(0);
        }
        for &i in &candidates {
            if before[i].row == b.row && !(b.conic.is_some() && b.curve.degree() == 1) {
                continue;
            }
            if let Some(ref lb) = env_budget {
                if !lb.charge_work(16, "mixed_curve_intersections") {
                    return Err("loop_budget_exceeded");
                }
            }
            let a = &mut before[i];
            pairs += 1;
            if pairs > 256 {
                return Err("pair_limit");
            }
            let line_pair = a.curve.degree() == 1 || b.curve.degree() == 1;
            if concentric_gap(a, b).is_some() {
                continue;
            }
            let mut overlap = false;
            let mut tee = false;
            #[allow(unused_mut)]
            let mut against_line = |line: &Piece, other: &Piece| {
                line_curve(&line.curve, &other.curve, eps).inspect_err(|&reason| {
                    #[cfg(feature = "engine-eval")]
                    if reason == "collinear_curve" {
                        overlaps.push(shadow::interval_probe(line, other, eps));
                    }
                    #[cfg(not(feature = "engine-eval"))]
                    let _ = reason;
                })
            };
            let mut found: Vec<(f64, f64)> = match (a.curve.degree(), b.curve.degree()) {
                (2, 2)
                    if a.conic.is_some()
                        && b.conic.is_some()
                        && a.curve.control_points() == b.curve.control_points() =>
                {
                    overlap = true;
                    vec![(0., 0.), (1., 1.)]
                }
                (2, 2) if separated_ends(a, b, eps).is_some() => vec![],
                (1, 1) => {
                    use geo::line_intersection::{line_intersection, LineIntersection};
                    let line = |c: &Curve| {
                        let p = c.point_at(0.);
                        let q = c.point_at(1.);
                        geo::Line::new((p.x, p.y), (q.x, q.y))
                    };
                    let pair = |p: geo::Coord<f64>| {
                        let fraction = |c: &Curve| {
                            let start = c.point_at(0.);
                            let d = c.point_at(1.) - start;
                            ((P::new(p.x, p.y) - start).dot(&d) / d.norm_squared()).clamp(0., 1.)
                        };
                        (fraction(&a.curve), fraction(&b.curve))
                    };
                    match line_intersection(line(&a.curve), line(&b.curve)) {
                        None => {
                            use geo::LineLocatePoint;
                            let mut contacts = vec![];
                            let da = a.curve.point_at(1.) - a.curve.point_at(0.);
                            let db = b.curve.point_at(1.) - b.curve.point_at(0.);
                            let noise = eps.min(32. * f64::EPSILON * da.norm().max(db.norm()));
                            // Only a transverse T contact can be rescued by roundoff.
                            if da.perp(&db).abs() > 1e-6 * da.norm() * db.norm() {
                                for (side, target, swap) in
                                    [(&a.curve, &b.curve, false), (&b.curve, &a.curve, true)]
                                {
                                    for t in [0., 1.] {
                                        let p = side.point_at(t);
                                        let Some(s) = line(target)
                                            .line_locate_point(&geo::Point::new(p.x, p.y))
                                        else {
                                            continue;
                                        };
                                        if s.min(1. - s)
                                            * (target.point_at(1.) - target.point_at(0.)).norm()
                                            > eps
                                            && (p - target.point_at(s)).norm() <= noise
                                        {
                                            tee = true;
                                            contacts.push(if swap { (s, t) } else { (t, s) });
                                        }
                                    }
                                }
                            }
                            contacts
                        }
                        Some(LineIntersection::Collinear { intersection }) => {
                            overlap = true;
                            vec![pair(intersection.start), pair(intersection.end)]
                        }
                        Some(LineIntersection::SinglePoint { intersection, .. }) => {
                            vec![pair(intersection)]
                        }
                    }
                }
                (1, 2 | 3) => against_line(a, b)?,
                (2 | 3, 1) => against_line(b, a)?
                    .into_iter()
                    .map(|(v, u)| (u, v))
                    .collect(),
                _ => a
                    .curve
                    .find_intersection(&b.curve, Some(spline_nodes::intersection_options()))
                    .map_err(|_| "solver")?
                    .into_iter()
                    .map(|hit| (hit.a().1, hit.b().1))
                    .collect(),
            };
            if hits.is_some() && overlap && a.row != b.row {
                overlaps.push(json!({"rows":[a.row,b.row],"spans":[a.span,b.span]}));
            }
            if found.len() > 9 {
                return Err("ambiguous_hits");
            }
            for u in [0., 1.] {
                for v in [0., 1.] {
                    if (a.curve.point_at(u) - b.curve.point_at(v)).norm() <= eps {
                        found.push((u, v));
                    }
                }
            }
            found.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
            found.dedup_by(|b, a| {
                (a.0 - b.0).abs() <= 64. * f64::EPSILON && (a.1 - b.1).abs() <= 64. * f64::EPSILON
            });
            for (u, v) in found {
                if ![u, v].iter().all(|t| (0.0..=1.).contains(t)) {
                    return Err("out_of_span");
                }
                let (pa, pb) = (a.curve.point_at(u), b.curve.point_at(v));
                let residual = (pa - pb).norm();
                if !residual.is_finite() || residual > tol {
                    return Err("residual");
                }
                let (ta, tb) = (a.curve.tangent_at(u), b.curve.tangent_at(v));
                let sine = ta.perp(&tb).abs() / (ta.norm() * tb.norm());
                let at_end = |t: f64| t.min(1. - t) <= 1e-10;
                let shared_end = at_end(u)
                    && at_end(v)
                    && (a.curve.point_at(u.round()) - b.curve.point_at(v.round())).norm() <= eps;
                if !shared_end && (!sine.is_finite() || (sine <= 1e-6 && !line_pair)) {
                    crate::cad_trace!("mixed.near_tangent","rows"=>[a.row,b.row],"t"=>[u,v],"sine"=>sine);
                    return Err("near_tangent");
                }
                let p = pa + (pb - pa) * 0.5;
                if a.row != b.row {
                    let parameters = [a.parameter(u, pa)?, b.parameter(v, pb)?];
                    count += 1;
                    if let Some(log) = &mut hits {
                        log.push(json!({"rows":[a.row,b.row],"spans":[a.span,b.span],
                        "parameters":parameters,"point":[p.x,p.y],"overlap_boundary":overlap,
                        "residual":residual,"tee_roundoff":tee && !shared_end,
                        "endpoint":shared_end,"near_tangent":!sine.is_finite() || sine<=1e-6}));
                    }
                }
                if hits.is_some() {
                    a.cuts.push((u, p));
                    b.cuts.push((v, p));
                }
            }
        }
    }
    Ok(count)
}

// The inscribed chord can cross a nearby finite line even when the arc
// misses it. Subdivide only the offending intervals, never the other line.
fn refine_chords(
    c: &mut Piece,
    lines: &[geo::Line<f64>],
    eps: f64,
    budget: &mut usize,
) -> Check<()> {
    use geo::line_intersection::line_intersection;
    if c.curve.degree() == 1 {
        return Ok(());
    }
    let mut pending: Vec<_> = c.cuts.windows(2).map(|w| (w[0], w[1])).collect();
    while let Some(((u, p), (v, q))) = pending.pop() {
        let chord = geo::Line::new((p.x, p.y), (q.x, q.y));
        let crosses = lines.iter().any(|line| {
            // A common station has already been checked on both sources.
            if [line.start, line.end]
                .iter()
                .any(|p| *p == chord.start || *p == chord.end)
            {
                return false;
            }
            line_intersection(chord, *line).is_some()
        });
        if crosses {
            let t = (u + v) * 0.5;
            let mid = c.curve.point_at(t);
            if *budget == 0 || t <= u || t >= v || (mid - p).norm().min((mid - q).norm()) <= eps {
                return Err("unresolved_chord_crossing");
            }
            *budget -= 1;
            c.cuts.push((t, mid));
            pending.extend([((u, p), (t, mid)), ((t, mid), (v, q))]);
        }
    }
    c.cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(())
}

fn concentric_gap(a: &Piece, b: &Piece) -> Option<f64> {
    let (x, y) = (a.conic?, b.conic?);
    let radius = |c: crate::transform::ProjectedArc| c.u.0.hypot(c.u.1);
    let circle = |c: crate::transform::ProjectedArc| {
        radius(c) == c.v.0.hypot(c.v.1) && c.u.0 * c.v.0 + c.u.1 * c.v.1 == 0.
    };
    let gap = (radius(x) - radius(y)).abs();
    (x.center == y.center && circle(x) && circle(y) && gap > 0.).then_some(gap)
}

// Reuse angular stations across concentric arcs. Independent inscribed chords
// can cross even when their exact circles have strictly different radii.
fn align_arcs(parts: &mut [Piece], eps: f64, budget: &mut usize) -> Check<()> {
    let mut extra = vec![Vec::new(); parts.len()];
    for (i, a) in parts.iter().enumerate() {
        let Some(arc) = a.conic else { continue };
        for b in parts.iter() {
            let Some(gap) = concentric_gap(a, b) else {
                continue;
            };
            if gap > a.scale().max(b.scale()) / 32. {
                continue;
            }
            let [lo, hi] = a.domain;
            for &(_, p) in &b.cuts {
                let d = p - P::new(arc.center.0, arc.center.1);
                let angle = ((d.y * arc.u.0 - d.x * arc.u.1) / arc.det())
                    .atan2((d.x * arc.v.1 - d.y * arc.v.0) / arc.det());
                let tau = std::f64::consts::TAU;
                let t = angle + tau * (((lo + hi) * 0.5 - angle) / tau).round();
                if t <= lo.min(hi) || t >= lo.max(hi) {
                    continue;
                }
                let (x, y) = arc.point(t);
                let point = P::new(x, y);
                if a.cuts
                    .iter()
                    .chain(extra[i].iter())
                    .any(|&(_, q)| (q - point).norm() <= eps)
                {
                    continue;
                }
                *budget = budget.checked_sub(1).ok_or("angular_station_limit")?;
                // Conic stations are sorted in source angle, not NURBS knots.
                extra[i].push((t, point));
            }
        }
    }
    for (a, add) in parts.iter_mut().zip(extra) {
        if add.is_empty() {
            continue;
        }
        let angle = |p: P| a.parameter(0., p);
        let mut stations = a
            .cuts
            .iter()
            .map(|&(_, p)| Ok((angle(p)?, p)))
            .collect::<Check<Vec<_>>>()?;
        stations.extend(add);
        let [lo, hi] = a.domain;
        for (t, _) in &mut stations {
            *t = (*t - lo) / (hi - lo);
        }
        stations.sort_by(|a, b| a.0.total_cmp(&b.0));
        a.cuts = stations;
    }
    Ok(())
}

pub fn compare(scene: &NormalizedScene) -> Check<Value> {
    if !(2..=32).contains(&scene.entities.len())
        || scene.truncated
        || scene.invalid_entities_skipped > 0
        || scene.missing_xrefs_count > 0
        || !scene.spline_errors.is_empty()
        || scene.omitted_regions.reason().is_some()
    {
        return Err("partition_inputs");
    }
    partition(&scene.entities.iter().collect::<Vec<_>>())
}

#[derive(Clone, Copy)]
struct PartitionFrame {
    offset: [f64; 2],
    diag: f64,
    tol: f64,
    eps: f64,
}

impl PartitionFrame {
    fn new<'a>(entities: impl Iterator<Item = &'a SceneEntity>) -> Check<Self> {
        let mut bounds = None;
        for e in entities {
            if !e.bbox.into_iter().all(crate::coord_is_valid) {
                return Err("bbox");
            }
            let b = normalize_bbox(e.bbox);
            bounds = Some(bounds.map_or(b, |a| union_box(a, b)));
        }
        let [x, y, x1, y1] = bounds.ok_or("bbox")?;
        let diag = (x1 - x).hypot(y1 - y);
        let eps = 512. * f64::EPSILON * diag;
        if !diag.is_finite() || eps <= 0. {
            return Err("scale");
        }
        Ok(Self {
            // Avoid destroying low bits by translating across zero.
            offset: [0_f64.clamp(x, x1), 0_f64.clamp(y, y1)],
            diag,
            tol: diag * spline_nodes::RELATIVE_DISTANCE,
            eps,
        })
    }

    fn resolve(frame: Option<Self>, entities: &[&SceneEntity]) -> Check<Self> {
        frame.map_or_else(|| Self::new(entities.iter().copied()), Ok)
    }
}

pub fn partition(entities: &[&SceneEntity]) -> Result<Value, &'static str> {
    partition_in(entities, None)
}

fn partition_in(entities: &[&SceneEntity], frame: Option<PartitionFrame>) -> Check<Value> {
    let PartitionFrame { offset, diag, tol, mut eps } = PartitionFrame::resolve(frame, entities)?;
    let mut parts = pieces(entities, offset)?;
    let mut min_gap: Option<f64> = None;
    for (j, b) in parts.iter().enumerate() {
        for a in &parts[..j] {
            if let Some(gap) = concentric_gap(a, b) {
                let (p, q) = (entities[a.row].bbox, entities[b.row].bbox);
                if p[0] > q[2] + eps || p[1] > q[3] + eps || q[0] > p[2] + eps || q[1] > p[3] + eps
                {
                    continue;
                }
                min_gap = Some(min_gap.map_or(gap, |g| g.min(gap)));
                if gap <= diag * 32. * f64::EPSILON {
                    return Err("concentric_gap_below_precision");
                }
                eps = eps.min(gap * 0.25);
            }
        }
    }
    let mut overlaps = vec![];
    let hits = intersections(&mut parts, tol, eps, &mut overlaps)?;
    let mut edges = vec![];
    let mut spline_deltas = vec![];
    let mut graph = vec![];
    // Adjacent conic pieces and independently evaluated end contacts can
    // differ by a few ulps. Both polygonizers must get the same vertices.
    let mut endpoints = RTree::<GeomWithData<[f64; 2], usize>>::new();
    let mut chord_count = 0usize;

    for c in &mut parts {
        let samples = if c.curve.degree() == 1 { 1 } else { 32 };
        for i in 0..=samples {
            let t = i as f64 / samples as f64;
            c.cuts.push((t, c.curve.point_at(t)));
        }
        c.cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        c.cuts
            .dedup_by(|b, a| (a.0 - b.0).abs() <= 1e-10 && (a.1 - b.1).norm() <= eps);

        chord_count += c.cuts.len().saturating_sub(1);
        if chord_count > 4096 {
            return Err("chord_limit");
        }
        for (_, p) in &mut c.cuts {
            let xy = [p.x, p.y];
            if let Some(q) = endpoints
                .locate_within_distance(xy, eps * eps)
                .min_by_key(|q| q.data)
            {
                *p = P::from(*q.geom());
            } else {
                endpoints.insert(GeomWithData::new(xy, endpoints.size()));
            }
        }
    }
    let lines: Vec<_> = parts
        .iter()
        .filter(|c| c.curve.degree() == 1)
        .flat_map(|c| {
            c.cuts.windows(2).map(|w| {
                let (a, b) = (w[0].1, w[1].1);
                geo::Line::new((a.x, a.y), (b.x, b.y))
            })
        })
        .collect();
    let refinement_limit = 512.min(4096 - chord_count);
    let mut budget = refinement_limit;
    for c in &mut parts {
        refine_chords(c, &lines, eps, &mut budget)?;
    }
    if min_gap.is_some() {
        align_arcs(&mut parts, eps, &mut budget)?;
    }
    for c in &parts {
        let span = if entities[c.row].etype == "SPLINE" {
            Some(
                entities[c.row]
                    .spline_map
                    .as_ref()
                    .and_then(|map| map.spans.iter().find(|s| s.index == c.span))
                    .ok_or("missing_spline_span")?,
            )
        } else {
            None
        };
        for pair in c.cuts.windows(2) {
            let [(u, a), (v, b)] = [pair[0], pair[1]];
            if u >= v || (a - b).norm() <= eps {
                crate::cad_trace!("mixed.split","row"=>c.row,"t"=>[u,v],"distance"=>(a-b).norm());
                return Err("ambiguous_split");
            }
            let interval = [c.parameter(u, a)?, c.parameter(v, b)?];
            let mut seg = OpenSeg::straight((a.x, a.y), (b.x, b.y), entities[c.row].layer.clone());
            if let Some(arc) = c.conic {
                let dt = interval[1] - interval[0];
                seg.delta_area = super::shallow::segment_area(arc.det(), dt);
            }
            seg.origin = Some(EdgeSource::whole(c.row, edges.len()));
            // Keep local parameters before conversion to possibly tiny knot domains.
            spline_deltas.push(match span {
                Some(s) => s.measure_piece(u, v).map(|(_, area, _)| area),
                None => Some(0.),
            });
            edges.push(
                json!({"row":c.row,"span":c.span,"parameters":interval,"points":[seg.a,seg.b]}),
            );
            graph.push(seg);
        }
    }
    // A second projection pass would create contacts between disjoint sources.
    let precision = spline_nodes::Precision {
        already_noded: true,
        keys: graph
            .iter()
            .filter_map(|s| s.origin.map(|o| o.chord))
            .collect(),
        tol: eps,
    };
    let (faces, trunc, reason) = extract_cycles_from_open_segments_local_with_limits(
        &graph,
        diag * 1e-6,
        diag * 1e-6,
        eps * eps,
        None,
        16384,
        Some(1000000),
        FacePolicy::LINE,
        Some(&precision),
    );
    if trunc || reason.is_some() {
        return Err("graph_budget");
    }
    #[cfg(feature = "polygonize-eval")]
    let (faces, engine) = {
        let mut faces = faces;
        let bounds = entities.iter().map(|e| e.source_z_bounds());
        let report = polygonize::plane(bounds)
            .and_then(|z| polygonize::replace(&graph, z, &mut faces));
        crate::cache_version::check_cancelled().map_err(|_| "cancelled")?;
        (faces, report.unwrap_or_else(|reason| json!({"used":"legacy","reason":reason})))
    };
    let mut result = vec![];
    for f in faces {
        let mut ids = vec![];
        let mut directed = vec![];
        let mut correction = vec![None; f.pts.len()];
        let mut has_spline = false;
        for (i, src) in f.origins.edges {
            let id = src.chord[1];
            let rev = src.interval == [1., 0.];
            if !rev && src.interval != [0., 1.] {
                crate::cad_trace!("mixed.extra","row"=>src.chord[0],"interval"=>src.interval,"edge"=>edges[id],"pts"=>[f.pts[i],f.pts[(i+1)%f.pts.len()]]);
                return Err("unexpected_chord_split");
            }
            let s = &graph[id];
            has_spline |= entities[src.chord[0]].etype == "SPLINE";
            let orient = |d: f64| if rev { -d } else { d };
            let delta = (orient(s.delta_area), spline_deltas[id].map(orient));
            if let Some(prev) = correction[i] {
                if prev != delta {
                    return Err("conflicting_curve_area");
                }
            }
            correction[i] = Some(delta);
            for (q, p) in [s.a, s.b].into_iter().zip([
                f.pts[(i + usize::from(rev)) % f.pts.len()],
                f.pts[(i + usize::from(!rev)) % f.pts.len()],
            ]) {
                if (q.0 - p[0]).hypot(q.1 - p[1]) > tol {
                    return Err("displaced_endpoint");
                }
            }
            ids.push(id + 1);
            directed.push((i, id + 1, rev));
        }
        ids.sort_unstable();
        ids.dedup();
        let chord_area = contour_signed_area(&f.pts);
        let mut arc_delta = 0.;
        let mut spline_delta = Some(0.);
        for item in correction {
            let (arc, spline) = item.ok_or("missing_edge_area")?;
            arc_delta += arc;
            spline_delta = spline_delta.zip(spline).map(|(total, d)| total + d);
        }
        // Never mix partial spline integrals with uncorrected rational spans.
        let sampled_area = chord_area + arc_delta;
        let area = sampled_area + spline_delta.unwrap_or(0.);
        if !area.is_finite() || area <= 0. {
            return Err("invalid_corrected_area");
        }
        result.push(
            json!({"source":ids,"directed":directed,"area":area,"chord_area":chord_area,
            "arc_delta":arc_delta,"sampled_area":sampled_area,"spline_delta":spline_delta,
            "has_spline":has_spline,"spline_sampled":spline_delta.is_none()}),
        );
    }
    let entities: Vec<_> = entities
        .iter()
        .map(|e| {
            json!({"type":e.etype,"handle":e.handle_hex,
        "document":e.source_document_id,"path":e.insert_handle_path,
        "spline_basis":e.spline_map.as_ref().map(|m|m.basis)})
        })
        .collect();
    let mut data = json!({"status":"candidate","offset":offset,"tol":tol,
        "min_concentric_gap":min_gap,"vertex_tolerance":eps,"span_count":parts.len(),"refinements":refinement_limit-budget});
    data["entities"] = Value::Array(entities);
    data["edges"] = Value::Array(edges);
    data["faces"] = Value::Array(result);
    data["hits"] = Value::Array(hits);
    data["overlaps"] = Value::Array(overlaps);
    #[cfg(feature = "polygonize-eval")]
    { data["polygonizer"] = engine; }
    Ok(data)
}

#[cfg(test)]
mod gap_tests {
    use super::*;

    #[test]
    fn frame_checks_every_bound_and_uses_the_nearest_origin() {
        let e = |bbox| SceneEntity { bbox, ..Default::default() };
        let a = e([-3., -9., 2., -7.]);
        let b = e([-1., -8., 3., -1.]);
        let frame = PartitionFrame::new([&a, &b].into_iter()).unwrap();
        assert_eq!(frame.offset, [0., -1.]);
        assert_eq!(frame.diag, 10.);
        for invalid in [f64::NAN, f64::INFINITY, 1e16] {
            let bad = e([invalid, -2., 4., -1.]);
            assert_eq!(PartitionFrame::new([&a, &bad].into_iter()).err(), Some("bbox"));
        }
        assert_eq!(PartitionFrame::new([&e([0.; 4])].into_iter()).err(), Some("scale"));
    }

    #[cfg(feature = "engine-eval")]
    #[test]
    fn framed_children_keep_the_parent_scale_and_reject_foreign_rows() {
        use acadrust::{entities::Line, CadDocument, EntityType};
        let mut doc = CadDocument::new();
        for (x, y, u, v) in [(4., 5., 6., 7.), (4., 7., 6., 5.),
                              (-4., 1., 100., 4.), (4., 10., 20., 2.)] {
            doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.))).unwrap();
        }
        let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let audit = audit_partition(&scene, &[0, 1, 2]).unwrap();
        let g = &audit(&[0, 1]).unwrap()["geometry"];
        assert_eq!(g["offset"], json!([0., 1.]));
        assert_eq!(g["vertex_tolerance"], json!(512. * f64::EPSILON * 104_f64.hypot(6.)));
        assert_eq!(g["hits"].as_array().unwrap().len(), 1);
        assert_eq!(audit(&[1, 3]).unwrap_err(), "foreign_group");
        assert_eq!(audit(&[1, 1]).unwrap_err(), "invalid_group");
        assert_eq!(audit(&[usize::MAX]).unwrap_err(), "invalid_group");
    }

    #[test]
    fn quadratic_contacts_across_units() {
        // y = 2t(1-t) and y = 3/8 meet at t = 1/4 and 3/4.
        for scale in [1., 1e-3, 1e-6, 1e3, 1e6] {
            let piece = |row, heights: [f64; 3]| {
                let points = heights.into_iter().enumerate()
                    .map(|(i, h)| Point3::new(i as f64 * scale / 2., h * scale, 1.))
                    .collect();
                Piece {
                    row,
                    span: 0,
                    curve: Curve::try_new(2, points, vec![0., 0., 0., 1., 1., 1.]).unwrap(),
                    domain: [0., 1.],
                    conic: None,
                    cuts: vec![],
                }
            };
            let mut parts = [piece(0, [0., 1., 0.]), piece(1, [0.375; 3])];
            let count = solve_intersections(
                &mut parts, scale * 1e-10, scale * 512. * f64::EPSILON, &mut vec![], None,
            ).unwrap();
            assert_eq!(count, 2);
            assert!(parts.iter().all(|p| p.cuts.is_empty()));
            let hits = intersections(&mut parts, scale * 1e-10, scale * 512. * f64::EPSILON,
                &mut vec![]).unwrap_or_else(|e| panic!("{scale}: {e}"));
            assert_eq!(hits.len(), 2, "scale={scale}: {hits:?}");
            for (h, expected) in hits.iter().zip([0.25, 0.75]) {
                for t in h["parameters"].as_array().unwrap() {
                    assert!((t.as_f64().unwrap() - expected).abs() < 1e-10);
                }
            }
        }
    }
}
