//! A picked straight edge may end inside a longer support. Never shorten
//! an overhang. Reconnect only a uniquely covered finite interval.
mod fixed;
use super::identity;
use crate::{drawing::geometry, CadError};
use acadrust::{entities::hatch::BoundaryPath, CadDocument, Handle};
pub(super) use fixed::{adjust, support};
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

// A shared interval must retain both original handles and both corners.
// Keep the proof per edge so a different valid support cannot take over
// silently after changing the neighbouring physical lines.
#[derive(Default, PartialEq)]
pub(super) struct Coverage {
    pub(super) handles: Vec<Handle>,
    pub(super) shared: Vec<(usize, Handle, Line)>,
    pub(super) fixed: Vec<(usize, Line)>,
}

fn contains(outer: Line, inner: Line) -> bool {
    use geo::Intersects;
    let l = geo::Line::new(geometry::coords(outer.p0), geometry::coords(outer.p1));
    [inner.p0, inner.p1]
        .into_iter()
        .all(|p| l.intersects(&geo::Point::from(geometry::coords(p))))
}

fn nested_cut(a: Line, b: Line, edge: Line) -> bool {
    contains(a, b)
        && !contains(b, a)
        && contains(b, edge)
        && [edge.p0, edge.p1]
            .into_iter()
            .any(|p| p == b.p0 || p == b.p1)
}

pub(super) fn resolve(
    doc: &CadDocument,
    path: &BoundaryPath,
    edges: &[Line],
    stationary: bool,
) -> Result<Coverage, CadError> {
    if !path.is_polyline() || edges.len() < path.boundary_handles.len() {
        return Err(invalid());
    }
    identity::unique(path)?;
    crate::drawing::path::check_pairs(edges.len(), path.boundary_handles.len())
        .map_err(CadError::invalid_args)?;
    let lines = fixed::sources(doc, path, edges.len())?;
    let mut fixed = Vec::new();
    let mut used = BTreeSet::new();
    let mut matched = Vec::new();
    let mut shared = Vec::new();
    // The saved HATCH vertex and a LINE end can each be independently
    // rounded. This is only a candidate filter. Both adjacent supports
    // must subsequently agree on one finite corner.
    let candidate = |l: Line, p: Point| {
        covers(l, p)
            || super::reconnect::rounding_box(p).any(|q| {
                (stationary || identity::adjacent(q, l.p0) || identity::adjacent(q, l.p1))
                    && covers(l, q)
            })
    };
    for (index, edge) in edges.iter().enumerate() {
        if edge.p0 == edge.p1 {
            return Err(invalid());
        }
        let mut hits = lines.iter().filter(|&&(_, l, read_only)| {
            if read_only {
                fixed::bounded(l, *edge)
            } else {
                candidate(l, edge.p0) && candidate(l, edge.p1)
            }
        });
        let &(h, line, read_only) = hits.next().ok_or_else(|| {
            CadError::invalid_args(format!(
                "no finite straight support for picked HATCH edge {index} ({:?} to {:?})",
                edge.p0, edge.p1
            ))
        })?;
        used.insert(h);
        if let Some(&(other, second, second_fixed)) = hits.next() {
            if read_only
                || second_fixed
                || hits.next().is_some()
                || edges.len() == path.boundary_handles.len()
            {
                return Err(invalid());
            }
            // An unchanged cut can lie on a long support and on a shorter
            // one ending exactly at that cut. Neither may be edited. Use
            // the enclosing line for the common corner test only.
            let (outer, inner) = if nested_cut(line, second, *edge) {
                ((h, line), other)
            } else if nested_cut(second, line, *edge) {
                ((other, second), h)
            } else {
                return Err(invalid());
            };
            used.insert(other);
            shared.push((index, inner, *edge));
            matched.push(outer);
        } else {
            if read_only {
                fixed.push((index, line));
            }
            matched.push((h, line));
        }
    }
    if used.len() != path.boundary_handles.len() {
        return Err(CadError::invalid_args("unused picked HATCH support"));
    }
    for ((&(_, a), &(_, b)), edge) in super::lines::pairs(&matched).zip(edges) {
        let p = edge.p1;
        if covers(a, p) && covers(b, p) {
            continue;
        }
        let corner = geometry::corner(a, b)?;
        if !super::reconnect::rounding_box(p)
            .any(|q| identity::adjacent(corner, q) && covers(a, q) && covers(b, q))
        {
            return Err(CadError::invalid_args(format!(
                "no common finite LINE support at picked HATCH corner {p:?}"
            )));
        }
    }
    Ok(Coverage {
        handles: matched.into_iter().map(|(h, _)| h).collect(),
        shared,
        fixed,
    })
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
