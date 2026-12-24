//! An explicit reconnect offsets one supporting line. Its two corners are
//! intersections with the adjacent supports, not intersections with any
//! nearby entity. The neighbours keep their opposite endpoints.
use super::lines::incident;
use super::repartition::{ordered, region, segments};
use crate::{drawing::snap, CadError};
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags as Flags},
    CadDocument, EntityType, Handle, Vector2,
};
use geo::{kernels::RobustKernel, Contains, Intersects, Kernel, Orientation, Polygon, Winding};
use kurbo::{Line, Point, Vec2};

fn invalid(message: &'static str) -> CadError {
    CadError::invalid_args(message)
}

fn validate_path(path: &BoundaryPath) -> Result<(), CadError> {
    let allowed = Flags::EXTERNAL.bits()
        | Flags::OUTERMOST.bits()
        | Flags::DERIVED.bits()
        | Flags::POLYLINE.bits();
    if path.flags.bits() & !allowed != 0 || path.flags.is_polyline() != path.is_polyline() {
        return Err(invalid("invalid or unsupported HATCH loop flags"));
    }
    Ok(())
}

fn validate_region(before: &Polygon, after: &Polygon, seeds: &[Vector2]) -> Result<(), CadError> {
    let order = before.exterior().winding_order();
    if order.is_none() || order != after.exterior().winding_order() {
        return Err(invalid("reversed HATCH loop"));
    }
    validate_seeds(Some(before), after, seeds)
}

pub(in crate::drawing) fn validate_seeds(
    before: Option<&Polygon>,
    after: &Polygon,
    seeds: &[Vector2],
) -> Result<(), CadError> {
    crate::drawing::path::check_pairs(after.exterior().0.len(), seeds.len())
        .map_err(CadError::invalid_args)?;
    // Some edge-defined hatches carry a placeholder outside the region.
    // Preserve that classification too. A seed on the boundary is ambiguous.
    for seed in seeds {
        let p = geo::Point::new(seed.x, seed.y);
        if !seed.x.is_finite()
            || !seed.y.is_finite()
            || after.exterior().intersects(&p)
            || before.is_some_and(|old| {
                old.exterior().intersects(&p) || old.contains(&p) != after.contains(&p)
            })
        {
            return Err(invalid("seed crossed HATCH boundary"));
        }
    }
    Ok(())
}

fn shifted(p: Point, offset: Vec2) -> Result<Point, CadError> {
    let q = p + offset;
    if !q.is_finite() || (offset.x != 0. && q.x == p.x) || (offset.y != 0. && q.y == p.y) {
        return Err(invalid("unrepresentable HATCH displacement"));
    }
    Ok(q)
}

fn corner(moved: Line, adjacent: Line) -> Result<Point, CadError> {
    // kurbo evaluates the intersection on its second argument. When a
    // component cancels near zero, evaluate on the other support as well.
    // Either candidate must pass the same two incidence predicates.
    let valid = |&p: &Point| p.is_finite() && incident(moved, p) && incident(adjacent, p);
    moved
        .crossing_point(adjacent)
        .filter(valid)
        .or_else(|| adjacent.crossing_point(moved).filter(valid))
        .ok_or_else(|| invalid("no unique finite HATCH corner"))
}

pub(super) fn oriented(
    doc: &CadDocument,
    h: Handle,
    old: Line,
    new: Line,
) -> Result<Line, CadError> {
    let direction = (old.p1 - old.p0).dot(new.p1 - new.p0);
    if !direction.is_finite() || direction <= 0. || !new.length().is_finite() {
        return Err(invalid("collapsed or reversed HATCH support"));
    }
    let source = snap::line(doc.get_entity(h).ok_or_else(|| invalid("missing LINE"))?)
        .map_err(CadError::invalid_args)?;
    // ordered() has already matched the two endpoints without direction.
    Ok(if source.p0 == old.p0 {
        new
    } else {
        new.reversed()
    })
}

fn write(path: &mut BoundaryPath, edges: &[Line]) {
    if let [BoundaryEdge::Polyline(poly)] = path.edges.as_mut_slice() {
        for (vertex, line) in poly.vertices.iter_mut().zip(edges) {
            vertex.x = line.p0.x;
            vertex.y = line.p0.y;
        }
    } else {
        for (edge, line) in path.edges.iter_mut().zip(edges) {
            if let BoundaryEdge::Line(edge) = edge {
                edge.start = Vector2::new(line.p0.x, line.p0.y);
                edge.end = Vector2::new(line.p1.x, line.p1.y);
            }
        }
    }
}

pub(super) fn corners(
    old: Line,
    prev: Line,
    next: Line,
    delta: [f64; 2],
) -> Result<[Point; 2], CadError> {
    let offset = Vec2::new(delta[0], delta[1]);
    let moved = Line::new(shifted(old.p0, offset)?, shifted(old.p1, offset)?);
    let direction = old.p1 - old.p0;
    let side = RobustKernel::orient2d(
        [0., 0.].into(),
        [direction.x, direction.y].into(),
        delta.into(),
    );
    if side == Orientation::Collinear {
        return Err(invalid("reconnect requires a transverse displacement"));
    }
    let a = corner(moved, prev.reversed())?;
    let b = corner(moved, next)?;
    // A near-tangential offset can vanish on the original world grid.
    for p in [a, b] {
        if RobustKernel::orient2d(
            snap::coords(old.p0).into(),
            snap::coords(old.p1).into(),
            snap::coords(p).into(),
        ) != side
        {
            return Err(invalid("lost transverse HATCH displacement"));
        }
    }
    Ok([a, b])
}

fn mixed(path: &BoundaryPath) -> bool {
    path.edges
        .iter()
        .any(|edge| matches!(edge, BoundaryEdge::CircularArc(_)))
}

pub(in crate::drawing) fn verify_reconnected(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
) -> Result<(), CadError> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing HATCH"));
    };
    if fill.paths.first().is_some_and(mixed) {
        super::arc_reconnect::verify(doc, id, target)
    } else {
        super::repartition::verify_line_paths(doc, id, target).map(|_| ())
    }
}

pub(in crate::drawing) fn reconnect(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    delta: [f64; 2],
) -> Result<Vec<(Handle, Line)>, CadError> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing HATCH"));
    };
    let [path] = fill.paths.as_slice() else {
        return Err(invalid("reconnect requires a single HATCH loop"));
    };
    validate_path(path)?;
    if mixed(path) {
        return super::arc_reconnect::reconnect(doc, id, target, delta);
    }
    let mut edges = segments(path)?;
    let handles = ordered(doc, path, &edges, None)?;
    let i = handles
        .iter()
        .position(|&h| h == target)
        .ok_or_else(|| invalid("missing moved HATCH support"))?;
    let old = edges[i];
    let before = region(&edges, old)?;
    // A valid simple ring has at least three edges. Keep both endpoints
    // of every unrelated segment, even at a one-ULP junction.
    let prev = (i + edges.len() - 1) % edges.len();
    let next = (i + 1) % edges.len();
    let indices = [i, prev, next];
    let original = indices.map(|j| edges[j]);
    let [a, b] = corners(old, edges[prev], edges[next], delta)?;
    edges[prev].p1 = a;
    edges[i] = Line::new(a, b);
    edges[next].p0 = b;
    let mut changes = Vec::new();
    for (j, previous) in indices.into_iter().zip(original) {
        let h = handles[j];
        changes.push((h, oriented(doc, h, previous, edges[j])?));
    }
    validate_region(&before, &region(&edges, edges[i])?, &fill.seed_points)?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(CadError::runtime("lost HATCH"));
    };
    write(&mut fill.paths[0], &edges);
    fill.common.raw_record = None;
    Ok(changes)
}
