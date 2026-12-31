//! Path identity is independent of source handle order. Exact subdivision
//! and clipped supports share association invariants but differ in extent.
use super::lines::{pairs, polygon};
use crate::{
    drawing::{
        geometry::{self, incident},
        relink::Partition,
    },
    CadError,
};
use acadrust::{entities::hatch::BoundaryPath, CadDocument, Handle, Vector2};
use geo::{Contains, Intersects, Polygon, Winding};
use kurbo::{Line, Point};
use std::collections::{HashMap, HashSet};
type P = Point;
fn invalid(reason: &'static str) -> CadError {
    CadError::invalid_args(reason)
}

pub(super) fn unique(path: &BoundaryPath) -> Result<(), CadError> {
    let mut seen = HashSet::new();
    if path
        .boundary_handles
        .iter()
        .any(|&h| h.is_null() || !seen.insert(h))
    {
        return Err(invalid("repeated or null HATCH support"));
    }
    Ok(())
}

pub(super) fn adjacent(x: Point, y: Point) -> bool {
    let near = |a: f64, b: f64| (a.next_down()..=a.next_up()).contains(&b);
    x.is_finite() && y.is_finite() && near(x.x, y.x) && near(x.y, y.y)
}
pub(super) fn edge(a: Point, b: Point) -> [[u64; 2]; 2] {
    let key = |v: f64| if v == 0. { 0 } else { v.to_bits() };
    let mut k = [[key(a.x), key(a.y)], [key(b.x), key(b.y)]];
    k.sort_unstable();
    k
}

pub(in crate::drawing) fn ordered(
    doc: &CadDocument,
    path: &BoundaryPath,
    edges: &[Line],
    p: Option<Partition>,
) -> Result<Vec<Handle>, CadError> {
    unique(path)?;
    let mut map = HashMap::new();
    for &h in &path.boundary_handles {
        let line = if let Some(p) = p.filter(|p| h == p.first) {
            if p.split {
                p.whole
            } else {
                Line::new(p.whole.p0, p.cut)
            }
        } else {
            geometry::line(
                doc.get_entity(h)
                    .ok_or_else(|| CadError::invalid_args("missing LINE support"))?,
            )
            .map_err(CadError::invalid_args)?
        };
        if map.insert(edge(line.p0, line.p1), h).is_some() {
            return Err(CadError::invalid_args("ambiguous HATCH support"));
        }
    }
    let mut handles = Vec::new();
    for &Line { p0: a, p1: b } in edges {
        handles.push(
            map.remove(&edge(a, b)).ok_or_else(|| {
                CadError::invalid_args("HATCH edge differs from its LINE support")
            })?,
        );
    }
    if !map.is_empty() {
        return Err(CadError::invalid_args("unused HATCH support"));
    }
    Ok(handles)
}

// Independent DWG segments may store adjacent representable coordinates at
// a junction. Only the topology comparison shares a vertex. The stored edges
// must each match a real support exactly and retain both original endpoints.
pub(super) fn region(edges: &[Line], whole: Line) -> Result<geo::Polygon, CadError> {
    let mut ring = Vec::new();
    for (a, b) in pairs(edges) {
        let (x, y) = (a.p1, b.p0);
        if !adjacent(x, y) {
            return Err(CadError::invalid_args("open HATCH junction"));
        }
        ring.push(if x == whole.p0 || x == whole.p1 { x } else { y });
    }
    polygon(&ring)
}

fn overlaps(l: Line, a: P, b: P) -> bool {
    let overlaps_axis =
        |x: f64, y: f64, u: f64, v: f64| x.min(y).max(u.min(v)) < x.max(y).min(u.max(v));
    if (l.p1.x - l.p0.x).abs() >= (l.p1.y - l.p0.y).abs() {
        overlaps_axis(a.x, b.x, l.p0.x, l.p1.x)
    } else {
        overlaps_axis(a.y, b.y, l.p0.y, l.p1.y)
    }
}

pub(super) fn support(doc: &CadDocument, h: Handle) -> Result<Line, CadError> {
    geometry::line(
        doc.get_entity(h)
            .ok_or_else(|| invalid("missing hatch support"))?,
    )
    .map_err(CadError::invalid_args)
}

pub(super) fn match_chain(
    doc: &CadDocument,
    lines: &[(Handle, Line)],
    chain: impl Iterator<Item = (P, P)>,
) -> Result<Vec<Line>, CadError> {
    crate::drawing::path::check_pairs(lines.len(), lines.len()).map_err(CadError::invalid_args)?;
    let mut used = std::collections::BTreeSet::new();
    let mut result = Vec::new();
    for (a, b) in chain {
        let mut matches = lines
            .iter()
            .filter(|&&(_, l)| overlaps(l, a, b) && incident(l, a) && incident(l, b));
        let &(h, _) = matches
            .next()
            .ok_or_else(|| invalid("missing support for stored edge"))?;
        if matches.next().is_some() || !used.insert(h) {
            return Err(invalid("ambiguous or repeated hatch support"));
        }
        result.push(support(doc, h)?);
    }
    if used.len() != lines.len() {
        return Err(invalid("unused hatch support"));
    }
    Ok(result)
}

pub(super) fn validate_region(
    before: &Polygon,
    after: &Polygon,
    seeds: &[Vector2],
) -> Result<(), CadError> {
    let order = before.exterior().winding_order();
    if order.is_none() || order != after.exterior().winding_order() {
        return Err(invalid("reversed HATCH loop"));
    }
    validate_seeds(Some(before), after, seeds, false)
}

pub(in crate::drawing) fn validate_seeds(
    before: Option<&Polygon>,
    after: &Polygon,
    seeds: &[Vector2],
    require_pick: bool,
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
                old.exterior().intersects(&p)
                    || (require_pick && !old.contains(&p))
                    || old.contains(&p) != after.contains(&p)
            })
        {
            return Err(invalid("seed crossed HATCH boundary"));
        }
    }
    Ok(())
}
