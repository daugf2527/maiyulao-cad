//! Two secants crossing inside the inner circle partition an annulus into
//! four faces. A vertex is the intersection of a specific LINE, a specific
//! CIRCLE and a signed branch. Handle order and edge traversal are immaterial.
use super::super::{
    identity,
    polyline::on_segment,
    reconnect::{shifted, validate_path},
};
use super::{
    invalid, pairs, signature, BoundaryEdge, BoundaryPath, CadDocument, CadError, Check, Edge,
    EntityType, Handle, Line, Path, Point, Span, SupportChange, Vector2, EPS,
};
use crate::drawing::geometry;
use acadrust::Vector3;
use cad_kernel::curves::biarc::arc_sweep_to_bulge;
use kurbo::{Arc, Vec2};
use std::collections::BTreeSet;

pub(in crate::drawing::hatch_loop) fn sector_paths(paths: &[BoundaryPath]) -> bool {
    paths.len() == 4
        && paths.iter().all(|p| {
            p.boundary_handles.len() == 4
                && matches!(p.edges.as_slice(), [BoundaryEdge::Polyline(poly)] if
            poly.vertices.len() == 4 && poly.vertices.iter().filter(|p| p.z != 0.).count() == 2)
        })
}

#[derive(Clone, Copy)]
struct Node {
    line: Handle,
    circle: Handle,
    positive: bool,
    old: Point,
    new: Point,
    arc: Arc,
}

struct Partition {
    nodes: Vec<Node>,
    handles: BTreeSet<Handle>,
    driver: Line,
}

fn roots(circle: Span, line: Line) -> Check<[Point; 2]> {
    let a = circle
        .arc
        .ok_or_else(|| invalid("missing annular CIRCLE"))?;
    let axis = (line.p1 - line.p0).normalize();
    let r = a.radii.x;
    let mut hits = circle
        .support_intersections(
            Span {
                chord: line,
                arc: None,
            },
            true,
        )
        .map_err(CadError::invalid_args)?;
    let [p, q] = hits.as_mut_slice() else {
        return Err(invalid("annular HATCH requires two secant intersections"));
    };
    if (*q - *p).dot(axis) < 0. {
        std::mem::swap(p, q);
    }
    // Avoid the parameter-to-world round trip on an exact diameter.
    if (line.p0 - a.center).cross(axis) == 0. {
        *p = a.center - axis * r;
        *q = a.center + axis * r;
    }
    let eps = EPS * a.center.x.abs().max(a.center.y.abs()).max(r);
    for (point, sign) in [(*p, -1.), (*q, 1.)] {
        if !point.is_finite()
            || !on_segment(line, point)
            || point == line.p0
            || point == line.p1
            || (point.distance(a.center) - r).abs() > eps
            || (point - a.center).dot(axis) * sign <= eps
        {
            return Err(invalid(
                "annular HATCH contact outside finite secant or ambiguous",
            ));
        }
    }
    Ok([*p, *q])
}

fn partition(
    doc: &CadDocument,
    path: &BoundaryPath,
    target: Handle,
    delta: Option<[f64; 2]>,
) -> Check<Partition> {
    let handles = path
        .boundary_handles
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    let mut circles = Vec::new();
    let mut lines = Vec::new();
    for &h in &handles {
        let entity = doc
            .get_entity(h)
            .ok_or_else(|| invalid("missing annular HATCH support"))?;
        match entity {
            EntityType::Circle(_) => {
                let path = Path::new(entity).map_err(CadError::invalid_args)?;
                let &[span] = path.spans.as_slice() else {
                    return Err(invalid("invalid annular CIRCLE"));
                };
                let arc = span
                    .arc
                    .ok_or_else(|| invalid("missing annular circle geometry"))?;
                circles.push((h, span, arc));
            }
            EntityType::Line(_) => {
                lines.push((h, geometry::line(entity).map_err(CadError::invalid_args)?))
            }
            _ => return Err(invalid("expected only annular LINE and CIRCLE supports")),
        }
    }
    if lines.first().is_some_and(|(h, _)| *h != target) {
        lines.reverse();
    }
    let (&[(driver, old), (fixed, cross)], &[(_, _, a), (_, _, b)]) =
        (lines.as_slice(), circles.as_slice())
    else {
        return Err(invalid("expected two LINE and two CIRCLE supports"));
    };
    let axis = old.p1 - old.p0;
    if driver != target
        || a.center != b.center
        || a.radii.x == b.radii.x
        || axis.dot(cross.p1 - cross.p0) != 0.
        || !geometry::incident(cross, a.center)
    {
        return Err(invalid(
            "expected concentric circles and a perpendicular stationary diameter",
        ));
    }
    let moved = if let Some([dx, dy]) = delta {
        let v = Vec2::new(dx, dy);
        if axis.cross(v) == 0. {
            return Err(invalid("annular HATCH needs transverse displacement"));
        }
        let moved = Line::new(shifted(old.p0, v)?, shifted(old.p1, v)?);
        if (moved.p1 - moved.p0).dot(cross.p1 - cross.p0) != 0. || geometry::incident(old, moved.p0)
        {
            return Err(invalid("lost annular HATCH transverse displacement"));
        }
        moved
    } else {
        old
    };
    let mut nodes = Vec::new();
    for (circle, span, arc) in circles {
        for (line, original, after) in [(driver, old, moved), (fixed, cross, cross)] {
            let before = roots(span, original)?;
            let next = roots(span, after)?;
            for (i, (old, new)) in before.into_iter().zip(next).enumerate() {
                nodes.push(Node {
                    line,
                    circle,
                    positive: i == 1,
                    old,
                    new,
                    arc,
                });
            }
        }
    }
    Ok(Partition {
        nodes,
        handles,
        driver: moved,
    })
}

fn edge(a: Node, b: Node, after: bool) -> Check<(Edge, f64)> {
    let chord = if after {
        Line::new(a.new, b.new)
    } else {
        Line::new(a.old, b.old)
    };
    if a.circle != b.circle && a.line == b.line && a.positive == b.positive {
        return Ok((
            Edge {
                handle: a.line,
                span: Span { chord, arc: None },
            },
            0.,
        ));
    }
    if a.circle != b.circle || a.line == b.line {
        return Err(invalid("invalid annular HATCH junction"));
    }
    let u = chord.p0 - a.arc.center;
    let v = chord.p1 - a.arc.center;
    let sweep = u.cross(v).atan2(u.dot(v));
    let arc = Arc {
        start_angle: u.angle(),
        sweep_angle: sweep,
        ..a.arc
    };
    // A quarter turn has an exact algebraic form. This avoids one ULP
    // drift from the double rounding of tan(pi/8) on a reverse edit.
    let bulge = if u.dot(v) == 0. {
        sweep.signum() / (1. + std::f64::consts::SQRT_2)
    } else {
        arc_sweep_to_bulge(sweep)
    };
    if !bulge.is_finite() || bulge == 0. || bulge.abs() >= 1. {
        return Err(invalid("ambiguous annular HATCH sweep"));
    }
    Ok((
        Edge {
            handle: a.circle,
            span: Span {
                chord,
                arc: Some(arc),
            },
        },
        bulge,
    ))
}

impl Partition {
    fn solve(&self, path: &mut BoundaryPath, seeds: &[Vector2]) -> Check<usize> {
        validate_path(path)?;
        identity::unique(path)?;
        if !path.flags.is_external()
            || !path.flags.is_derived()
            || path
                .boundary_handles
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
                != self.handles
        {
            return Err(invalid("inconsistent annular HATCH supports"));
        }
        let [BoundaryEdge::Polyline(poly)] = path.edges.as_mut_slice() else {
            return Err(invalid("expected annular HATCH polyline"));
        };
        if !poly.is_closed {
            return Err(invalid("open annular HATCH"));
        }
        let mut nodes = Vec::new();
        for &v in &poly.vertices {
            let mut matches = self.nodes.iter().filter(|p| p.old == geometry::xy(v));
            let Some(&node) = matches.next() else {
                return Err(invalid("stale annular HATCH vertex"));
            };
            if matches.next().is_some() {
                return Err(invalid("ambiguous annular HATCH vertex"));
            }
            nodes.push(node);
        }
        let mut used = BTreeSet::new();
        let mut before = Vec::new();
        let mut after = Vec::new();
        for ((&a, &b), v) in pairs(&nodes).zip(&mut poly.vertices) {
            let (old, bulge) = edge(a, b, false)?;
            let (new, next) = edge(a, b, true)?;
            if !used.insert(old.handle) || v.z != bulge {
                return Err(invalid("stale or repeated annular HATCH edge"));
            }
            before.push(old);
            after.push(new);
            *v = Vector3::new(a.new.x, a.new.y, next);
        }
        let sig = signature(&before, seeds)?;
        if sig != signature(&after, seeds)? {
            return Err(invalid("annular HATCH changed seed ownership or winding"));
        }
        let mut picks = sig.1.iter().enumerate().filter(|(_, w)| **w != 0);
        let Some((i, _)) = picks.next() else {
            return Err(invalid("missing annular HATCH pick"));
        };
        if picks.next().is_some() {
            return Err(invalid("ambiguous annular HATCH pick"));
        }
        Ok(i)
    }
}

fn solve(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
    delta: Option<[f64; 2]>,
) -> Check<(Vec<BoundaryPath>, Line)> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing annular HATCH"));
    };
    if !sector_paths(&fill.paths) || fill.seed_points.len() != fill.paths.len() {
        return Err(invalid("expected four annular faces and four picks"));
    }
    let grid = partition(doc, &fill.paths[0], target, delta)?;
    let mut paths = fill.paths.clone();
    let mut picks = BTreeSet::new();
    for p in &mut paths {
        if !picks.insert(grid.solve(p, &fill.seed_points)?) {
            return Err(invalid("repeated annular HATCH pick"));
        }
    }
    Ok((paths, grid.driver))
}

pub(in crate::drawing::hatch_loop) fn sectors_verify(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
) -> Check<()> {
    solve(doc, id, target, None).map(|_| ())
}

pub(in crate::drawing::hatch_loop) fn sectors_move(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    delta: [f64; 2],
) -> Check<Vec<(Handle, SupportChange)>> {
    let (paths, line) = solve(doc, id, target, Some(delta))?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(CadError::runtime("lost annular HATCH"));
    };
    fill.paths = paths;
    fill.common.raw_record = None;
    Ok(vec![(target, SupportChange::Straight(line))])
}
