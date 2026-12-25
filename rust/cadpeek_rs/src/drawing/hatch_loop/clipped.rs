//! A picked straight edge may end inside a longer support. Never shorten
//! an overhang. Only an exact driver may move and its far corners stay fixed.
use super::identity::{self, support};
use crate::{drawing::geometry, CadError};
use acadrust::{entities::hatch::BoundaryPath, CadDocument, Handle};
use kurbo::{Line, Point};
use std::collections::BTreeSet;

fn invalid() -> CadError {
    CadError::invalid_args("ambiguous or stale picked LINE support")
}

fn covers(line: Line, p: Point) -> bool {
    let between = |a: f64, b: f64, c: f64| a.min(b) <= c && c <= a.max(b);
    between(line.p0.x, line.p1.x, p.x)
        && between(line.p0.y, line.p1.y, p.y)
        && geo::Intersects::intersects(
            &geo::Line::new(geometry::coords(line.p0), geometry::coords(line.p1)),
            &geo::Point::new(p.x, p.y),
        )
}

pub(super) fn resolve(
    doc: &CadDocument,
    path: &BoundaryPath,
    edges: &[Line],
    target: Handle,
) -> Result<Vec<Handle>, CadError> {
    if !path.flags.is_derived() || !path.is_polyline() || edges.len() != path.boundary_handles.len()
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
        let &(h, l) = hits.next().ok_or_else(invalid)?;
        if hits.next().is_some()
            || !used.insert(h)
            || (h == target && l != *edge && l != edge.reversed())
        {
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
