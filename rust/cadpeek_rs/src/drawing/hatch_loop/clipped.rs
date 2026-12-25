//! A picked straight edge may end inside a longer support. Never shorten
//! an overhang. Reconnect only a uniquely covered finite interval.
pub(super) mod brace;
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
        if identity::adjacent(p, prev) && identity::adjacent(moved, next) && moved - offset == p {
            return Ok(moved);
        }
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

// A shared interval must retain both handles and its certified corners.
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

pub(super) fn nested_cut(a: Line, b: Line, edge: Line) -> bool {
    contains(a, b)
        && !contains(b, a)
        && contains(b, edge)
        && [edge.p0, edge.p1]
            .into_iter()
            .any(|p| p == b.p0 || p == b.p1)
}

fn oblique_interior(line: Line, p: Point) -> bool {
    let bounds = kurbo::Rect::from_points(line.p0, line.p1);
    bounds.x0 < p.x && p.x < bounds.x1 && bounds.y0 < p.y && p.y < bounds.y1
}

// The stored corner can round onto an endpoint's ordinate even when
// the actual intersection lies strictly inside both source segments.
// This is a candidate test only. Prove the finite crossing below.
fn interior_candidate(line: Line, p: Point) -> bool {
    let bounds = kurbo::Rect::from_points(line.p0, line.p1);
    bounds.x0 != bounds.x1
        && bounds.y0 != bounds.y1
        && super::reconnect::rounding_box(p).any(|q| oblique_interior(line, q) && covers(line, q))
}

fn finite_corner(a: Line, b: Line, p: Point) -> bool {
    geometry::hit(a, b)
        .ok()
        .flatten()
        .is_some_and(|q| identity::adjacent(p, q) && covers(a, q) && covers(b, q))
}

// At an interior clipping point, one step on the coarse world-coordinate
// axis may span several steps on the other axis along an oblique LINE.
// Require a proper finite crossing, the stored axis coordinate verbatim
// and a common representable witness. Never adjust the saved vertex here.
fn interior_crossing(a: Line, b: Line, p: Point) -> bool {
    let (slope, axis) = if oblique_interior(a, p) {
        (a, b)
    } else {
        (b, a)
    };
    let on_axis = |v: f64, a: f64, b: f64| a.min(b) < v && v < a.max(b);
    if !oblique_interior(slope, p)
        || !(axis.p0.x == p.x && axis.p1.x == p.x && on_axis(p.y, axis.p0.y, axis.p1.y)
            || axis.p0.y == p.y && axis.p1.y == p.y && on_axis(p.x, axis.p0.x, axis.p1.x))
    {
        return false;
    }
    let segment = |l: Line| geo::Line::new(geometry::coords(l.p0), geometry::coords(l.p1));
    geo::line_intersection::line_intersection(segment(a), segment(b))
        .is_some_and(|hit| hit.is_proper())
        && super::reconnect::rounding_box(p)
            .any(|q| oblique_interior(slope, q) && covers(slope, q) && covers(axis, q))
}

// A cut into an oblique, immutable span can have a nonzero stored
// residual even at a proper crossing. Preserve it relative to the two
// actual intersections, never by translating the oblique span itself.
pub(super) fn preserve_fixed(
    wall: Line,
    pick: Point,
    side: Line,
    delta: [f64; 2],
    next: &mut Point,
) -> Result<(), CadError> {
    if !oblique_interior(side, pick) || !interior_crossing(wall, side, pick) {
        return Ok(());
    }
    let offset = kurbo::Vec2::new(delta[0], delta[1]);
    let moved = Line::new(wall.p0 + offset, wall.p1 + offset);
    let crossing = |axis| geometry::hit(axis, side).ok().flatten().ok_or_else(invalid);
    let original = crossing(wall)?;
    let changed = crossing(moved)?;
    let residual = pick - original;
    if residual == kurbo::Vec2::ZERO {
        return Ok(());
    }
    let saved = changed + residual;
    if !identity::adjacent(changed, *next)
        || saved - changed != residual
        || original + (saved - changed) != pick
        || !interior_crossing(moved, side, saved)
        || !covers(moved, saved)
    {
        return Err(invalid());
    }
    *next = saved;
    Ok(())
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
    let supported = |l: Line, p: Point| {
        covers(l, p)
            || super::reconnect::rounding_box(p).any(|q| {
                (stationary || identity::adjacent(q, l.p0) || identity::adjacent(q, l.p1))
                    && covers(l, q)
            })
    };
    let candidate = |l: Line, p: Point| supported(l, p) || interior_candidate(l, p);
    for (index, edge) in edges.iter().enumerate() {
        if edge.p0 == edge.p1 {
            return Err(invalid());
        }
        let mut hits = lines.iter().filter(|&&(_, l, read_only)| {
            if read_only {
                fixed::candidate(l, *edge)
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
            // Record both the enclosing LINE and the nested LINE. A shared
            // cut may change only at a certified common endpoint.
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
    for (index, ((&(_, a), &(_, b)), edge)) in super::lines::pairs(&matched).zip(edges).enumerate()
    {
        let p = edge.p1;
        // A rounded perpendicular coordinate of a fixed span must
        // correspond to an actual point shared by both finite sources.
        // Never extend a read-only span to satisfy the HATCH.
        let next = (index + 1) % edges.len();
        if fixed::needs_crossing(&fixed, index, p) || fixed::needs_crossing(&fixed, next, p) {
            if finite_corner(a, b, p) || interior_crossing(a, b, p) {
                continue;
            }
            return Err(invalid());
        }
        if covers(a, p) && covers(b, p) || interior_crossing(a, b, p) {
            continue;
        }
        // An oblique interior candidate must have passed the paired
        // crossing proof above. The endpoint rule cannot certify it.
        if !supported(a, p) || !supported(b, p) {
            if finite_corner(a, b, p) {
                continue;
            }
            return Err(CadError::invalid_args(format!(
                "uncertified interior LINE crossing at picked HATCH corner {p:?}"
            )));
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
        return Err(CadError::invalid_args(
            "reversed or off-line picked HATCH neighbour",
        ));
    }
    let forward = (prev - fixed).dot(source.p1 - source.p0) > 0.;
    let end = if forward { source.p1 } else { source.p0 };
    // A stored vertex and the physical end can round independently.
    // For an axial slide carry each original coordinate, provided both
    // have the same rounding witness before and after the translation.
    let delta = next - prev;
    let moved = end + delta;
    let axial = (source.p0.x == source.p1.x && delta.x == 0.)
        || (source.p0.y == source.p1.y && delta.y == 0.);
    let joint = |a, b| super::reconnect::rounding_box(a).any(|q| identity::adjacent(q, b));
    // A proper interior pick leaves the physical overhang stationary,
    // even when the excess is only one representable step.
    let interior = (end - prev).dot(prev - fixed) > 0.;
    let retain = axial
        && !interior
        && joint(prev, end)
        && joint(next, moved)
        && moved - delta == end
        && (moved - if forward { source.p0 } else { source.p1 }).dot(next - fixed) > 0.;
    if !retain && covers(source, next) && prev != source.p0 && prev != source.p1 {
        return Ok(None);
    }
    let next = if retain { moved } else { next };
    let result = if forward {
        Line::new(source.p0, next)
    } else {
        Line::new(next, source.p1)
    };
    // resolve() has already certified the corner against both adjoining
    // supports. If the stored vertex and the unchanged physical end each
    // rounded independently, retain one common witness on both spans.
    // verify_reconnected() checks the adjoining support again after edits.
    let anchor = if forward { source.p0 } else { source.p1 };
    let retained = covers(result, fixed)
        || super::reconnect::rounding_box(fixed)
            .any(|q| identity::adjacent(anchor, q) && covers(source, q) && covers(result, q));
    if !retained || !result.length().is_finite() {
        return Err(CadError::invalid_args(format!(
            "lost fixed end of picked HATCH neighbour at {fixed:?}"
        )));
    }
    Ok(Some(result))
}
