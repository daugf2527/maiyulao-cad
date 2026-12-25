//! An explicit reconnect offsets one supporting line. Its two corners are
//! intersections with the adjacent supports, not intersections with any
//! nearby entity. The neighbours keep their opposite endpoints.
use super::{
    identity::{ordered, region, validate_region},
    repartition::segments,
};
use crate::drawing::geometry::{corner, Span};
use crate::{drawing::geometry, CadError};
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags as Flags},
    CadDocument, EntityType, Handle, Vector2,
};
use geo::{kernels::RobustKernel, Kernel, Orientation};
use kurbo::{Line, Point, Vec2};

fn invalid(message: &'static str) -> CadError {
    CadError::invalid_args(message)
}

pub(in crate::drawing) fn validate_path(path: &BoundaryPath) -> Result<(), CadError> {
    let allowed = Flags::EXTERNAL.bits()
        | Flags::OUTERMOST.bits()
        | Flags::DERIVED.bits()
        | Flags::POLYLINE.bits();
    if path.flags.bits() & !allowed != 0 || path.flags.is_polyline() != path.is_polyline() {
        return Err(invalid("invalid or unsupported HATCH loop flags"));
    }
    Ok(())
}

pub(super) fn shifted(p: Point, offset: Vec2) -> Result<Point, CadError> {
    let q = p + offset;
    if !q.is_finite() || (offset.x != 0. && q.x == p.x) || (offset.y != 0. && q.y == p.y) {
        return Err(invalid("unrepresentable HATCH displacement"));
    }
    Ok(q)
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
    let source = geometry::line(doc.get_entity(h).ok_or_else(|| invalid("missing LINE"))?)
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

#[derive(Clone, Copy, PartialEq)]
pub(in crate::drawing) enum SupportChange {
    Straight(Line),
    ArcEndpoint { start: bool, angle: f64 },
}

fn junction(old: Line, moved: Line, other: Span, first: bool) -> Result<Point, CadError> {
    if other.arc.is_some() {
        return super::arc_reconnect::intersection(old, moved, other, first);
    }
    corner(
        moved,
        if first {
            other.chord.reversed()
        } else {
            other.chord
        },
    )
}

pub(super) fn corners(
    old: Line,
    prev: Span,
    next: Span,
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
    let a = junction(old, moved, prev, true)?;
    let b = junction(old, moved, next, false)?;
    // A near-tangential offset can vanish on the original world grid.
    for p in [a, b] {
        if RobustKernel::orient2d(
            geometry::coords(old.p0).into(),
            geometry::coords(old.p1).into(),
            geometry::coords(p).into(),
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
    if fill.paths.len() == 1 && fill.paths.first().is_some_and(mixed) {
        super::arc_reconnect::verify(doc, id, target)
    } else {
        if let [path] = fill.paths.as_slice() {
            let edges = segments(path)?;
            if ordered(doc, path, &edges, None).is_err() {
                super::clipped::resolve(doc, path, &edges, target)?;
                return Ok(());
            }
        }
        super::repartition::verify_line_paths(doc, id, target).map(|_| ())
    }
}

pub(in crate::drawing) fn reconnect(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    delta: [f64; 2],
) -> Result<Vec<(Handle, SupportChange)>, CadError> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing HATCH"));
    };
    let mut owners = fill
        .paths
        .iter()
        .enumerate()
        .filter(|(_, p)| p.boundary_handles.contains(&target));
    let (index, path) = owners
        .next()
        .ok_or_else(|| invalid("missing HATCH support"))?;
    if owners.next().is_some() {
        return Err(invalid("reconnect target drives multiple HATCH paths"));
    }
    validate_path(path)?;
    if mixed(path) {
        if fill.paths.len() != 1 {
            return Err(invalid("mixed reconnect requires one HATCH loop"));
        }
        return super::arc_reconnect::reconnect(doc, id, target, delta);
    }
    let mut edges = segments(path)?;
    let (handles, clipped) = match ordered(doc, path, &edges, None) {
        Ok(handles) => (handles, false),
        Err(_) if fill.paths.len() == 1 && path.is_polyline() => {
            (super::clipped::resolve(doc, path, &edges, target)?, true)
        }
        Err(e) => return Err(e),
    };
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
    let straight = |chord| Span { chord, arc: None };
    let support = |j: usize| {
        if clipped {
            super::clipped::aligned(super::identity::support(doc, handles[j])?, edges[j])
        } else {
            Ok(edges[j])
        }
    };
    let [a, b] = corners(
        support(i)?,
        straight(support(prev)?),
        straight(support(next)?),
        delta,
    )?;
    edges[prev].p1 = a;
    edges[i] = Line::new(a, b);
    edges[next].p0 = b;
    let mut changes = Vec::new();
    for (j, previous) in indices.into_iter().zip(original) {
        let h = handles[j];
        let line = if clipped && h == target {
            super::clipped::driver(super::identity::support(doc, h)?, previous, edges[j], delta)?
        } else if clipped {
            let source = super::identity::support(doc, h)?;
            let Some(line) = super::clipped::neighbour(source, previous, edges[j])? else {
                continue;
            };
            line
        } else {
            oriented(doc, h, previous, edges[j])?
        };
        changes.push((h, SupportChange::Straight(line)));
    }
    let after = region(&edges, edges[i])?;
    validate_region(&before, &after, &fill.seed_points)?;
    for (other, sibling) in fill.paths.iter().enumerate() {
        if other == index {
            continue;
        }
        validate_path(sibling)?;
        if changes
            .iter()
            .any(|(h, _)| sibling.boundary_handles.contains(h))
        {
            return Err(invalid("changed neighbour drives another HATCH path"));
        }
        let ring = segments(sibling)?;
        ordered(doc, sibling, &ring, None)?;
        let first = *ring.first().ok_or_else(|| invalid("empty sibling loop"))?;
        let island = region(&ring, first)?;
        if super::lines::nested(&before, &island)? != super::lines::nested(&after, &island)? {
            return Err(invalid("reconnect changes HATCH nesting"));
        }
    }
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(CadError::runtime("lost HATCH"));
    };
    write(&mut fill.paths[index], &edges);
    fill.common.raw_record = None;
    Ok(changes)
}
