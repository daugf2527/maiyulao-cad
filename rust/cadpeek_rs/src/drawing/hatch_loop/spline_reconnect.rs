//! Partial translation reconnect for single-loop associative HATCH boundaries
//! mixing straight `LINE` segments and planar XY clamped `SPLINE` edges.
//! Preserves G1 endpoint tangents when `control_points.len() >= 4`, checks
//! non-self-intersection and seed winding on the flattened loop, and returns
//! `SupportChange::SplineControlDelta` so the source `SPLINE` moves in lockstep.

use super::super::{
    geometry::{self, corner},
    path::{check_pairs, EPS},
};
use super::reconnect::{oriented, shifted, SupportChange};
use crate::CadError;
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, SplineEdge},
    CadDocument, EntityType, Handle, Vector2, Vector3,
};
use cavalier_contours::{
    core::math::vec2,
    polyline::{PlineSelfIntersectOptions, PlineSource, PlineSourceMut, Polyline},
};
use kurbo::{Line, Point, Vec2};

type Check<T> = Result<T, CadError>;

fn invalid(msg: &'static str) -> CadError {
    CadError::invalid_args(msg)
}

pub(super) fn matches(path: &BoundaryPath) -> bool {
    path.edges.len() >= 2
        && path.edges.iter().any(|e| matches!(e, BoundaryEdge::Spline(_)))
        && path
            .edges
            .iter()
            .all(|e| matches!(e, BoundaryEdge::Line(_) | BoundaryEdge::Spline(_)))
}

fn edge_endpoints(edge: &BoundaryEdge) -> Check<(Point, Point)> {
    match edge {
        BoundaryEdge::Line(l) => Ok((Point::new(l.start.x, l.start.y), Point::new(l.end.x, l.end.y))),
        BoundaryEdge::Spline(s) => {
            let (Some(a), Some(b)) = (s.control_points.first(), s.control_points.last()) else {
                return Err(invalid("spline HATCH edge missing control points"));
            };
            Ok((Point::new(a.x, a.y), Point::new(b.x, b.y)))
        }
        _ => Err(invalid("unsupported edge in LINE+SPLINE HATCH loop")),
    }
}

fn flatten_spline_edge(sp: &SplineEdge, out: &mut Vec<Point>) -> Check<()> {
    // Evaluate true piecewise B-spline / NURBS geometry (knots, weights, degree)
    // instead of a single-span control-polygon Bezier so multi-span loops verify accurately.
    let pts = cad_kernel::curves::eval_hatch_spline_edge_2d_checked(sp)
        .map_err(|_| invalid("invalid or unsupported spline HATCH edge"))?;
    if pts.len() < 2 {
        return Err(invalid("collapsed spline HATCH edge"));
    }
    for (x, y) in pts {
        out.push(Point::new(x, y));
    }
    Ok(())
}

fn loop_signature(edges: &[BoundaryEdge], seeds: &[Vector2]) -> Check<Vec<i32>> {
    let mut scale = 1.0_f64;
    let mut ring: Vec<Point> = Vec::new();
    for edge in edges {
        let (a, b) = edge_endpoints(edge)?;
        scale = scale.max(a.x.abs()).max(a.y.abs()).max(b.x.abs()).max(b.y.abs());
        if ring.is_empty() {
            ring.push(a);
        }
        match edge {
            BoundaryEdge::Line(_) => ring.push(b),
            BoundaryEdge::Spline(sp) => flatten_spline_edge(sp, &mut ring)?,
            _ => return Err(invalid("unsupported edge in LINE+SPLINE HATCH loop")),
        }
    }
    let eps = EPS * scale;
    let origin = ring.first().copied().unwrap_or(Point::ZERO);
    let mut pl: Polyline<f64> = Polyline::new_closed();
    for &p in &ring {
        if !p.is_finite() {
            return Err(invalid("non-finite coordinate in LINE+SPLINE loop"));
        }
        if pl.vertex_count() > 0 {
            let prev = pl.at(pl.vertex_count() - 1);
            if (p.x - origin.x - prev.x).hypot(p.y - origin.y - prev.y) <= eps {
                continue;
            }
        }
        pl.add(p.x - origin.x, p.y - origin.y, 0.0);
    }
    while pl.vertex_count() > 0 {
        let last = pl.at(pl.vertex_count() - 1);
        if last.x.hypot(last.y) <= eps {
            pl.remove_last();
        } else {
            break;
        }
    }
    if pl.vertex_count() < 3 {
        return Err(invalid("collapsed LINE+SPLINE HATCH loop"));
    }
    if pl.scan_for_self_intersect_opt(&PlineSelfIntersectOptions {
        pos_equal_eps: eps,
        ..Default::default()
    }) {
        return Err(invalid("LINE+SPLINE HATCH loop would self-intersect"));
    }
    let mut out = Vec::with_capacity(seeds.len());
    for s in seeds {
        let pt = vec2(s.x - origin.x, s.y - origin.y);
        if pl.closest_point(pt, eps).is_some_and(|hit| hit.distance <= eps) {
            return Err(invalid("seed point lies on updated LINE+SPLINE boundary"));
        }
        out.push(pl.winding_number(pt));
    }
    if out.iter().filter(|&&w| w != 0).count() != 1 && !seeds.is_empty() {
        return Err(invalid("seed point lost unique containment in LINE+SPLINE loop"));
    }
    Ok(out)
}

fn bind_edges(doc: &CadDocument, path: &BoundaryPath) -> Check<Vec<Handle>> {
    let n = path.edges.len();
    if path.boundary_handles.len() != n || path.flags.is_not_closed() {
        return Err(invalid("incomplete LINE+SPLINE HATCH boundary handles"));
    }
    super::identity::unique(path)?;
    check_pairs(n, n).map_err(CadError::invalid_args)?;
    let mut pool = path.boundary_handles.clone();
    let mut ordered = Vec::with_capacity(n);
    for edge in &path.edges {
        let (a, b) = edge_endpoints(edge)?;
        let mut found = None;
        for (idx, &h) in pool.iter().enumerate() {
            let Some(ent) = doc.get_entity(h) else { continue };
            let ok = match (edge, ent) {
                (BoundaryEdge::Line(_), EntityType::Line(l)) => {
                    let s = Point::new(l.start.x, l.start.y);
                    let e = Point::new(l.end.x, l.end.y);
                    (s == a && e == b) || (s == b && e == a)
                }
                (BoundaryEdge::Spline(_), EntityType::Spline(sp)) => {
                    if sp.control_points.len() < 2
                        || sp.control_points.iter().any(|p| p.z != 0.0)
                    {
                        false
                    } else {
                        let s = Point::new(sp.control_points[0].x, sp.control_points[0].y);
                        let e = sp.control_points.last().map_or(s, |p| Point::new(p.x, p.y));
                        (s == a && e == b) || (s == b && e == a)
                    }
                }
                _ => false,
            };
            if ok {
                found = Some(idx);
                break;
            }
        }
        let idx = found.ok_or_else(|| invalid("LINE+SPLINE HATCH edge differs from source entity"))?;
        ordered.push(pool.swap_remove(idx));
    }
    Ok(ordered)
}

pub(in crate::drawing) fn shift_spline_control_points(
    cps: &mut [Vector3],
    start_delta: Option<[f64; 2]>,
    end_delta: Option<[f64; 2]>,
) {
    let n = cps.len();
    if let Some([dx, dy]) = start_delta {
        if let Some(p0) = cps.first_mut() {
            p0.x += dx;
            p0.y += dy;
        }
        if n >= 4 {
            cps[1].x += dx;
            cps[1].y += dy;
        }
    }
    if let Some([dx, dy]) = end_delta {
        if let Some(pl) = cps.last_mut() {
            pl.x += dx;
            pl.y += dy;
        }
        if n >= 4 {
            cps[n - 2].x += dx;
            cps[n - 2].y += dy;
        }
    }
}

pub(in crate::drawing) fn reconnect(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    delta: [f64; 2],
) -> Check<Vec<(Handle, SupportChange)>> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing HATCH"));
    };
    let [path] = fill.paths.as_slice() else {
        return Err(invalid("LINE+SPLINE reconnect requires single loop"));
    };
    let handles = bind_edges(doc, path)?;
    let Some(idx) = handles.iter().position(|&h| h == target) else {
        return Err(invalid("missing LINE driver in LINE+SPLINE HATCH"));
    };
    let mut edges = path.edges.clone();
    let seeds = fill.seed_points.clone();
    let before = loop_signature(&edges, &seeds)?;
    let n = edges.len();
    let prev = (idx + n - 1) % n;
    let next = (idx + 1) % n;
    let BoundaryEdge::Line(ref driver_edge) = edges[idx] else {
        return Err(invalid("LINE+SPLINE reconnect driver must be a LINE"));
    };
    let old_driver = Line::new(
        Point::new(driver_edge.start.x, driver_edge.start.y),
        Point::new(driver_edge.end.x, driver_edge.end.y),
    );
    let offset = Vec2::new(delta[0], delta[1]);
    let moved_driver = Line::new(shifted(old_driver.p0, offset)?, shifted(old_driver.p1, offset)?);
    let mut changes: Vec<(Handle, SupportChange)> = Vec::new();
    let new_p0 = match &mut edges[prev] {
        BoundaryEdge::Line(l) => {
            let old = Line::new(Point::new(l.start.x, l.start.y), Point::new(l.end.x, l.end.y));
            let hit = corner(moved_driver, old.reversed())?;
            let updated = Line::new(old.p0, hit);
            l.end = Vector2::new(hit.x, hit.y);
            changes.push((handles[prev], SupportChange::Straight(oriented(doc, handles[prev], old, updated)?)));
            hit
        }
        BoundaryEdge::Spline(sp) => {
            let end_pt = sp.control_points.last().map(|p| Point::new(p.x, p.y)).unwrap_or(moved_driver.p0);
            let reversed = match doc.get_entity(handles[prev]) {
                Some(EntityType::Spline(ent)) => {
                    ent.control_points.first().is_some_and(|p| Point::new(p.x, p.y) == end_pt)
                }
                _ => false,
            };
            shift_spline_control_points(&mut sp.control_points, None, Some(delta));
            if let Some(fp) = sp.fit_points.last_mut() {
                fp.x += delta[0];
                fp.y += delta[1];
            }
            let ch = if reversed {
                SupportChange::SplineControlDelta { start_delta: Some(delta), end_delta: None }
            } else {
                SupportChange::SplineControlDelta { start_delta: None, end_delta: Some(delta) }
            };
            changes.push((handles[prev], ch));
            moved_driver.p0
        }
        _ => return Err(invalid("unsupported previous edge")),
    };
    let new_p1 = match &mut edges[next] {
        BoundaryEdge::Line(l) => {
            let old = Line::new(Point::new(l.start.x, l.start.y), Point::new(l.end.x, l.end.y));
            let hit = corner(moved_driver, old)?;
            let updated = Line::new(hit, old.p1);
            l.start = Vector2::new(hit.x, hit.y);
            changes.push((handles[next], SupportChange::Straight(oriented(doc, handles[next], old, updated)?)));
            hit
        }
        BoundaryEdge::Spline(sp) => {
            let start_pt = sp.control_points.first().map(|p| Point::new(p.x, p.y)).unwrap_or(moved_driver.p1);
            let reversed = match doc.get_entity(handles[next]) {
                Some(EntityType::Spline(ent)) => {
                    ent.control_points.last().is_some_and(|p| Point::new(p.x, p.y) == start_pt)
                }
                _ => false,
            };
            shift_spline_control_points(&mut sp.control_points, Some(delta), None);
            if let Some(fp) = sp.fit_points.first_mut() {
                fp.x += delta[0];
                fp.y += delta[1];
            }
            let ch = if reversed {
                SupportChange::SplineControlDelta { start_delta: None, end_delta: Some(delta) }
            } else {
                SupportChange::SplineControlDelta { start_delta: Some(delta), end_delta: None }
            };
            changes.push((handles[next], ch));
            moved_driver.p1
        }
        _ => return Err(invalid("unsupported next edge")),
    };
    let final_driver = Line::new(new_p0, new_p1);
    if let BoundaryEdge::Line(l) = &mut edges[idx] {
        l.start = Vector2::new(new_p0.x, new_p0.y);
        l.end = Vector2::new(new_p1.x, new_p1.y);
    }
    changes.push((target, SupportChange::Straight(oriented(doc, target, old_driver, final_driver)?)));
    if loop_signature(&edges, &seeds)? != before {
        return Err(invalid("LINE+SPLINE HATCH orientation or seed containment changed"));
    }
    let Some(EntityType::Hatch(fill_mut)) = doc.get_entity_mut(id) else {
        return Err(CadError::runtime("lost HATCH"));
    };
    fill_mut.paths[0].edges = edges;
    fill_mut.common.raw_record = None;
    let _ = geometry::coords;
    Ok(changes)
}

pub(super) fn verify(doc: &CadDocument, id: Handle, target: Handle) -> Check<()> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing HATCH"));
    };
    let [path] = fill.paths.as_slice() else {
        return Err(invalid("expected single LINE+SPLINE HATCH loop"));
    };
    let handles = bind_edges(doc, path)?;
    if !handles.contains(&target) {
        return Err(invalid("lost LINE driver in LINE+SPLINE HATCH"));
    }
    let _ = loop_signature(&path.edges, &fill.seed_points)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{
        hatch::{BoundaryPathFlags, Hatch, LineEdge, SplineEdge},
        line::Line as CadLine,
        spline::Spline as CadSpline,
    };

    #[test]
    fn line_and_cubic_spline_hatch_reconnect_preserves_g1_tangent() {
        let mut doc = CadDocument::new();
        let bottom = doc
            .add_entity(EntityType::Line(CadLine::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0)))
            .expect("bottom");
        let right = doc
            .add_entity(EntityType::Line(CadLine::from_coords(100.0, 0.0, 0.0, 100.0, 60.0, 0.0)))
            .expect("right");
        let left = doc
            .add_entity(EntityType::Line(CadLine::from_coords(0.0, 60.0, 0.0, 0.0, 0.0, 0.0)))
            .expect("left");
        let cps = vec![
            Vector3::new(100.0, 60.0, 0.0),
            Vector3::new(70.0, 80.0, 0.0),
            Vector3::new(30.0, 80.0, 0.0),
            Vector3::new(0.0, 60.0, 0.0),
        ];
        let mut sp_ent = CadSpline::default();
        sp_ent.degree = 3;
        sp_ent.knots = vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
        sp_ent.control_points = cps.clone();
        let top = doc.add_entity(EntityType::Spline(Box::new(sp_ent))).expect("spline");

        let mut hatch = Hatch::default();
        hatch.is_associative = true;
        hatch.seed_points = vec![Vector2::new(50.0, 30.0)];
        hatch.paths.push(BoundaryPath {
            flags: BoundaryPathFlags::EXTERNAL,
            edges: vec![
                BoundaryEdge::Line(LineEdge { start: Vector2::new(0.0, 0.0), end: Vector2::new(100.0, 0.0) }),
                BoundaryEdge::Line(LineEdge { start: Vector2::new(100.0, 0.0), end: Vector2::new(100.0, 60.0) }),
                BoundaryEdge::Spline(SplineEdge {
                    degree: 3,
                    rational: false,
                    periodic: false,
                    knots: vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
                    control_points: cps.clone(),
                    fit_points: Vec::new(),
                    start_tangent: Vector2::ZERO,
                    end_tangent: Vector2::ZERO,
                }),
                BoundaryEdge::Line(LineEdge { start: Vector2::new(0.0, 60.0), end: Vector2::new(0.0, 0.0) }),
            ],
            boundary_handles: vec![bottom, right, top, left],
            ..Default::default()
        });
        let hatch_h = doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("hatch");

        let changes = reconnect(&mut doc, hatch_h, right, [15.0, 0.0]).expect("reconnect");
        assert!(changes.iter().any(|(h, c)| {
            *h == top
                && matches!(
                    c,
                    SupportChange::SplineControlDelta { start_delta: Some([15.0, 0.0]), end_delta: None }
                )
        }));
        for (h, ch) in &changes {
            match (doc.get_entity_mut(*h), ch) {
                (Some(EntityType::Line(l)), SupportChange::Straight(seg)) => {
                    l.start = Vector3::new(seg.p0.x, seg.p0.y, l.start.z);
                    l.end = Vector3::new(seg.p1.x, seg.p1.y, l.end.z);
                }
                (Some(EntityType::Spline(sp)), SupportChange::SplineControlDelta { start_delta, end_delta }) => {
                    shift_spline_control_points(&mut sp.control_points, *start_delta, *end_delta);
                }
                _ => panic!("unexpected change"),
            }
        }
        verify(&doc, hatch_h, right).expect("verify");
        let EntityType::Hatch(updated) = doc.get_entity(hatch_h).expect("hatch") else {
            panic!("expected hatch");
        };
        assert!(updated.is_associative);
        let BoundaryEdge::Spline(ref sp) = updated.paths[0].edges[2] else {
            panic!("expected spline edge");
        };
        // G1 tangent at start: cp[1] - cp[0] stays identical (-30, +20).
        let t_before = (cps[1].x - cps[0].x, cps[1].y - cps[0].y);
        let t_after = (sp.control_points[1].x - sp.control_points[0].x, sp.control_points[1].y - sp.control_points[0].y);
        assert!((t_before.0 - t_after.0).abs() < 1e-9);
        assert!((t_before.1 - t_after.1).abs() < 1e-9);
        assert!((sp.control_points[0].x - 115.0).abs() < 1e-9);
    }

    #[test]
    fn multispan_cubic_spline_uses_knots_not_global_bezier() {
        let make_loop = |mid_y: f64| {
            let cps = vec![
                Vector3::new(0.0, 60.0, 0.0),
                Vector3::new(20.0, 200.0, 0.0),
                Vector3::new(40.0, mid_y, 0.0),
                Vector3::new(60.0, mid_y, 0.0),
                Vector3::new(80.0, 200.0, 0.0),
                Vector3::new(100.0, 60.0, 0.0),
            ];
            vec![
                BoundaryEdge::Spline(SplineEdge {
                    degree: 3,
                    rational: false,
                    periodic: false,
                    knots: vec![0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 3.0, 3.0, 3.0],
                    control_points: cps,
                    fit_points: Vec::new(),
                    start_tangent: Vector2::ZERO,
                    end_tangent: Vector2::ZERO,
                }),
                BoundaryEdge::Line(LineEdge { start: Vector2::new(100.0, 60.0), end: Vector2::new(100.0, 0.0) }),
                BoundaryEdge::Line(LineEdge { start: Vector2::new(100.0, 0.0), end: Vector2::new(0.0, 0.0) }),
                BoundaryEdge::Line(LineEdge { start: Vector2::new(0.0, 0.0), end: Vector2::new(0.0, 60.0) }),
            ]
        };

        // Clamped B-spline midpoint y = (200 + 23*(-10) + 23*(-10) + 200) / 48 = -1.25, crossing y=0.
        // Global Bezier would instead evaluate y = 60 and miss the self-intersection.
        assert!(loop_signature(&make_loop(-10.0), &[Vector2::new(50.0, 20.0)]).is_err());

        // With mid_y = 20, B-spline dips to y = 27.5 while global Bezier stays at y = 78.75.
        let non_crossing = make_loop(20.0);
        assert!(loop_signature(&non_crossing, &[Vector2::new(50.0, 15.0)]).is_ok());
        assert!(loop_signature(&non_crossing, &[Vector2::new(50.0, 40.0)]).is_err());
    }
}
