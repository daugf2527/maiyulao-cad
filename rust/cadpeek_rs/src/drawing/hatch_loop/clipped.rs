//! A picked straight edge may end inside a longer support. Never shorten
//! an overhang. Reconnect only a uniquely covered finite interval.
use super::identity::{self, support};
use crate::{drawing::geometry, CadError};
use acadrust::{entities::hatch::BoundaryPath, CadDocument, Handle};
use kurbo::{Line, Point};
use std::collections::BTreeSet;

fn invalid() -> CadError {
    CadError::invalid_args("ambiguous or stale picked LINE support")
}

use super::polyline::on_segment as covers;

pub(super) fn aligned(source: Line, edge: Line) -> Result<Line, CadError> {
    let direction = (source.p1 - source.p0).dot(edge.p1 - edge.p0);
    if !direction.is_finite() || direction == 0. {
        return Err(invalid());
    }
    Ok(if direction > 0. {
        source
    } else {
        source.reversed()
    })
}

// The visible HATCH interval may occupy only part of the driving LINE.
// Translate free ends with the line, extending them only when a new
// intersection lies beyond the translated span.
pub(super) fn driver(
    source: Line,
    old: Line,
    new: Line,
    delta: [f64; 2],
) -> Result<Line, CadError> {
    let directed = aligned(source, old)?;
    let axis = new.p1 - new.p0;
    let direction = axis.dot(old.p1 - old.p0);
    if !direction.is_finite() || direction <= 0. {
        return Err(invalid());
    }
    let offset = kurbo::Vec2::new(delta[0], delta[1]);
    let end = |p: Point, prev: Point, next: Point, outward: kurbo::Vec2| {
        if p == prev {
            return Ok(next);
        }
        let moved = super::reconnect::shifted(p, offset)?;
        let excess = (moved - next).dot(outward);
        if !excess.is_finite() {
            return Err(invalid());
        }
        Ok(if excess > 0. { moved } else { next })
    };
    let line = Line::new(
        end(directed.p0, old.p0, new.p0, -axis)?,
        end(directed.p1, old.p1, new.p1, axis)?,
    );
    if !covers(line, new.p0) || !covers(line, new.p1) || !line.length().is_finite() {
        return Err(invalid());
    }
    Ok(if directed == source {
        line
    } else {
        line.reversed()
    })
}

pub(super) fn resolve(
    doc: &CadDocument,
    path: &BoundaryPath,
    edges: &[Line],
    target: Handle,
) -> Result<Vec<Handle>, CadError> {
    if !path.is_polyline()
        || !path.boundary_handles.contains(&target)
        || edges.len() != path.boundary_handles.len()
    {
        return Err(invalid());
    }
    identity::unique(path)?;
    crate::drawing::path::check_pairs(edges.len(), edges.len()).map_err(CadError::invalid_args)?;
    let lines = path
        .boundary_handles
        .iter()
        .map(|&h| Ok((h, support(doc, h)?)))
        .collect::<Result<Vec<_>, CadError>>()?;
    let mut used = BTreeSet::new();
    let mut ids = Vec::new();
    for edge in edges {
        let mut hits = lines
            .iter()
            .filter(|(_, l)| covers(*l, edge.p0) && covers(*l, edge.p1));
        let &(h, _) = hits.next().ok_or_else(invalid)?;
        if hits.next().is_some() || !used.insert(h) {
            return Err(invalid());
        }
        ids.push(h);
    }
    Ok(ids)
}

pub(super) fn neighbour(source: Line, old: Line, new: Line) -> Result<Option<Line>, CadError> {
    let (fixed, prev, next) = if old.p0 == new.p0 {
        (old.p0, old.p1, new.p1)
    } else {
        (old.p1, old.p0, new.p0)
    };
    if (prev - fixed).dot(next - fixed) <= 0. || !geometry::incident(source, next) {
        return Err(invalid());
    }
    if covers(source, next) && prev != source.p0 && prev != source.p1 {
        return Ok(None);
    }
    let forward = (prev - fixed).dot(source.p1 - source.p0) > 0.;
    let result = if forward {
        Line::new(source.p0, next)
    } else {
        Line::new(next, source.p1)
    };
    if !covers(result, fixed) || !result.length().is_finite() {
        return Err(invalid());
    }
    Ok(Some(result))
}
