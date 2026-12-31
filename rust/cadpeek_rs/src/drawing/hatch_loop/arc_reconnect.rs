//! A straight driver with line or circular neighbours in a single loop. Use native circular bulges only for topology checks. Never
//! approximate the loop with chords or rewrite an untouched arc.
mod picked;
mod sectors;
pub(super) mod shared;
use super::{
    lines::pairs,
    reconnect::{corners, oriented, SupportChange},
};
use crate::{
    drawing::path::{check_pairs, Path, Span, EPS},
    CadError,
};
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, CircularArcEdge},
    CadDocument, EntityType, Handle, Vector2,
};
use cavalier_contours::{
    core::math::vec2,
    polyline::{PlineSelfIntersectOptions, PlineSource, PlineSourceMut, Polyline},
};
use kurbo::{Line, Point};
pub(super) use sectors::{sector_paths, sectors_move, sectors_verify};
use std::f64::consts::TAU;

pub(super) fn picked(path: &BoundaryPath) -> bool {
    matches!(path.edges.as_slice(), [BoundaryEdge::Polyline(p)] if p.vertices.iter().any(|v| v.z != 0.))
}

type Check<T> = Result<T, CadError>;
fn invalid(reason: &'static str) -> CadError {
    CadError::invalid_args(reason)
}

#[derive(Clone, Copy)]
struct Edge {
    handle: Handle,
    span: Span,
}

// Keep a strict one-to-one relationship. Angles at zero and a complete
// turn can differ between an ARC record and its HATCH copy.
fn same_arc(a: &CircularArcEdge, b: &acadrust::entities::Arc) -> bool {
    // A clockwise HATCH stores the negated angles in reverse order.
    // Compare in the stored direction so negation cannot hide a stale edge.
    let (start, end) = if a.counter_clockwise {
        (b.start_angle, b.end_angle)
    } else {
        (-b.end_angle, -b.start_angle)
    };
    a.center.x == b.center.x
        && a.center.y == b.center.y
        && a.radius == b.radius
        && a.start_angle.rem_euclid(TAU) == start.rem_euclid(TAU)
        && a.end_angle.rem_euclid(TAU) == end.rem_euclid(TAU)
}

fn bind(doc: &CadDocument, path: &BoundaryPath) -> Check<Vec<Edge>> {
    let n = path.edges.len();
    if n < 4 || n != path.boundary_handles.len() || path.flags.is_not_closed() {
        return Err(invalid("incomplete mixed HATCH path"));
    }
    super::identity::unique(path)?;
    check_pairs(n, n).map_err(CadError::invalid_args)?;
    let mut sources = Vec::with_capacity(n);
    for &handle in &path.boundary_handles {
        let e = doc
            .get_entity(handle)
            .ok_or_else(|| invalid("missing mixed support"))?;
        let curve = Path::new(e).map_err(CadError::invalid_args)?;
        let &[span] = curve.spans.as_slice() else {
            return Err(invalid("expected individual LINE or ARC"));
        };
        sources.push((e, Edge { handle, span }));
    }
    let mut edges = Vec::with_capacity(n);
    for edge in &path.edges {
        let mut hits = sources
            .iter()
            .enumerate()
            .filter_map(|(i, &(src, mut part))| {
                let chord = &mut part.span.chord;
                match (edge, src) {
                    (BoundaryEdge::Line(l), EntityType::Line(_)) => {
                        let a = Point::new(l.start.x, l.start.y);
                        let b = Point::new(l.end.x, l.end.y);
                        if (a, b) == (chord.p1, chord.p0) {
                            *chord = chord.reversed();
                        }
                        if (a, b) != (chord.p0, chord.p1) {
                            return None;
                        }
                    }
                    (BoundaryEdge::CircularArc(a), EntityType::Arc(b)) if same_arc(a, b) => {
                        if !a.counter_clockwise {
                            *chord = chord.reversed();
                            part.span.arc = Some(part.span.arc?.reversed());
                        }
                    }
                    _ => return None,
                }
                Some((i, part))
            });
        let (i, part) = hits
            .next()
            .ok_or_else(|| invalid("mixed HATCH edge differs from LINE or ARC"))?;
        if hits.next().is_some() {
            return Err(invalid("ambiguous mixed HATCH support"));
        }
        sources.swap_remove(i);
        edges.push(part);
    }
    Ok(edges)
}

fn signature(edges: &[Edge], seeds: &[Vector2]) -> Check<(bool, Vec<i32>)> {
    check_pairs(edges.len(), seeds.len()).map_err(CadError::invalid_args)?;
    let origin = edges
        .first()
        .ok_or_else(|| invalid("empty mixed loop"))?
        .span
        .chord
        .p0;
    let scale = edges
        .iter()
        .flat_map(|e| [e.span.chord.p0, e.span.chord.p1])
        .fold(0_f64, |scale, p| scale.max(p.x.abs()).max(p.y.abs()));
    let eps = EPS * scale;
    let mut pl = Polyline::new_closed();
    for (a, b) in pairs(edges) {
        let p = a.span.chord.p1;
        let q = b.span.chord.p0;
        let joined = if a.span.arc.is_some() || b.span.arc.is_some() {
            p.distance(q) <= eps
        } else {
            super::identity::adjacent(p, q)
        };
        if !joined || a.span.chord.length() <= eps {
            return Err(invalid("open or collapsed mixed HATCH junction"));
        }
        for (point, bulge) in a.span.bulge_vertices() {
            let v = point - origin;
            if !v.is_finite() {
                return Err(invalid("invalid local HATCH coordinate"));
            }
            pl.add(v.x, v.y, bulge);
        }
    }
    let area = pl.area();
    if !area.is_finite()
        || area == 0.
        || pl.scan_for_self_intersect_opt(&PlineSelfIntersectOptions {
            pos_equal_eps: eps,
            ..Default::default()
        })
    {
        return Err(invalid("invalid or self-intersecting mixed HATCH"));
    }
    let mut winding = Vec::new();
    for s in seeds {
        let point = vec2(s.x - origin.x, s.y - origin.y);
        if !point.x.is_finite()
            || !point.y.is_finite()
            || !pl
                .closest_point(point, eps)
                .is_some_and(|p| p.distance.is_finite() && p.distance > eps)
        {
            return Err(invalid("ambiguous mixed HATCH seed"));
        }
        winding.push(pl.winding_number(point));
    }
    Ok((area.is_sign_positive(), winding))
}

fn read(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
) -> Check<(Vec<Edge>, [usize; 3], Vec<Vector2>)> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing HATCH"));
    };
    let [path] = fill.paths.as_slice() else {
        return Err(invalid("expected a single mixed loop"));
    };
    let edges = bind(doc, path)?;
    let i = edges
        .iter()
        .position(|e| e.handle == target)
        .ok_or_else(|| invalid("missing target LINE"))?;
    let n = edges.len();
    let indices = [i, (i + n - 1) % n, (i + 1) % n];
    if edges[i].span.arc.is_some() {
        return Err(invalid("reconnect requires a straight driver"));
    }
    Ok((edges, indices, fill.seed_points.clone()))
}

pub(in crate::drawing) fn verify(doc: &CadDocument, id: Handle, target: Handle) -> Check<()> {
    if picked::applies(doc, id) {
        return picked::verify(doc, id, target);
    }
    let (edges, _, seeds) = read(doc, id, target)?;
    signature(&edges, &seeds)?;
    Ok(())
}

// Parallel motion preserves the sign of the radial projection along a
// secant. Crossing the tangent would destroy this branch identity.
pub(super) fn intersection(old: Line, moved: Line, span: Span, first: bool) -> Check<Point> {
    let arc = span.arc.ok_or_else(|| invalid("missing adjacent arc"))?;
    // Use the same intersection frame in either loop winding. The line
    // always runs from the far endpoint toward the circular junction.
    let (old, moved) = if first {
        (old.reversed(), moved.reversed())
    } else {
        (old, moved)
    };
    let at = old.p1;
    let axis = (old.p1 - old.p0).normalize();
    let side = |p: Point| axis.dot(p - arc.center);
    let ambiguous = || invalid("reconnect requires straight neighbours at ambiguous arc contacts");
    let roots = |line| -> Check<[Point; 2]> {
        let hits = span
            .support_intersections(
                Span {
                    chord: line,
                    arc: None,
                },
                true,
            )
            .map_err(CadError::invalid_args)?;
        let [a, b] = hits.as_slice() else {
            return Err(ambiguous());
        };
        if !a.is_finite() || !b.is_finite() || side(*a).signum() == side(*b).signum() {
            return Err(ambiguous());
        }
        Ok([*a, *b])
    };
    let original = roots(old)?;
    let branch = side(at);
    if !branch.is_finite() || branch.abs() <= EPS * arc.radii.x {
        return Err(ambiguous());
    }
    let pick = |[a, b]: [Point; 2]| {
        if side(a).signum() == branch.signum() {
            a
        } else {
            b
        }
    };
    let scale = at.x.abs().max(at.y.abs()).max(arc.radii.x);
    if pick(original).distance(at) > EPS * scale {
        return Err(ambiguous());
    }
    Ok(pick(roots(moved)?))
}

fn adjust_arc(span: &mut Span, first: bool) -> Check<SupportChange> {
    let arc = span
        .arc
        .as_mut()
        .ok_or_else(|| invalid("missing neighbour ARC"))?;
    let point = if first { span.chord.p0 } else { span.chord.p1 };
    let radial = point - arc.center;
    let old_angle = if first {
        arc.start_angle
    } else {
        arc.start_angle + arc.sweep_angle
    };
    let movement = cavalier_contours::core::math::delta_angle(old_angle, radial.angle());
    let sweep = arc.sweep_angle + if first { -movement } else { movement };
    if !sweep.is_finite()
        || sweep.abs() >= TAU
        || sweep == 0.
        || sweep.signum() != arc.sweep_angle.signum()
    {
        return Err(invalid(
            "adjacent ARC would collapse or cross its fixed endpoint",
        ));
    }
    let angle = radial.angle().rem_euclid(TAU);
    if first {
        arc.start_angle = angle;
    }
    arc.sweep_angle = sweep;
    Ok(SupportChange::ArcEndpoint {
        start: first == (sweep > 0.),
        angle,
    })
}

pub(in crate::drawing) fn reconnect(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    delta: [f64; 2],
) -> Check<Vec<(Handle, SupportChange)>> {
    if picked::applies(doc, id) {
        return picked::reconnect(doc, id, target, delta);
    }
    let (mut edges, indices, seeds) = read(doc, id, target)?;
    let before = signature(&edges, &seeds)?;
    let [i, prev, next] = indices;
    let original = indices.map(|j| edges[j].span.chord);
    let [a, b] = corners(original[0], edges[prev].span, edges[next].span, delta)?;
    edges[i].span.chord = Line::new(a, b);
    edges[prev].span.chord.p1 = a;
    edges[next].span.chord.p0 = b;
    let mut result = Vec::new();
    for (j, old) in indices.into_iter().zip(original) {
        let e = &mut edges[j];
        let change = if e.span.arc.is_some() {
            adjust_arc(&mut e.span, j == next)?
        } else {
            SupportChange::Straight(oriented(doc, e.handle, old, e.span.chord)?)
        };
        result.push((e.handle, change));
    }
    if signature(&edges, &seeds)? != before {
        return Err(invalid("mixed HATCH orientation or seed changed"));
    }
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(CadError::runtime("lost HATCH"));
    };
    for (j, (_, change)) in indices.into_iter().zip(&result) {
        match (&mut fill.paths[0].edges[j], *change) {
            (BoundaryEdge::Line(l), SupportChange::Straight(_)) => {
                let line = edges[j].span.chord;
                l.start = Vector2::new(line.p0.x, line.p0.y);
                l.end = Vector2::new(line.p1.x, line.p1.y);
            }
            (BoundaryEdge::CircularArc(a), SupportChange::ArcEndpoint { start, angle }) => {
                let field = if start == a.counter_clockwise {
                    &mut a.start_angle
                } else {
                    &mut a.end_angle
                };
                *field = if a.counter_clockwise {
                    angle
                } else {
                    (-angle).rem_euclid(TAU)
                };
            }
            _ => return Err(CadError::runtime("lost mixed HATCH edge")),
        }
    }
    fill.common.raw_record = None;
    Ok(result)
}
