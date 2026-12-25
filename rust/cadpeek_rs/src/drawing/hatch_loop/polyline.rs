//! Resolve picked edges on straight, possibly retraced open polylines.
//! Only comparison geometry is normalized. Each source keeps its vertices.
use super::{identity, lines::pairs};
use crate::{drawing::geometry, CadError};
use acadrust::{entities::hatch::BoundaryPath, CadDocument, EntityType, Handle};
use kurbo::{Line, Point};
use std::collections::{BTreeSet, HashSet};

fn invalid(reason: &'static str) -> CadError {
    CadError::invalid_args(reason)
}

pub(super) fn spans(doc: &CadDocument, h: Handle) -> Result<Vec<Line>, CadError> {
    let entity = doc
        .get_entity(h)
        .ok_or_else(|| invalid("missing HATCH support"))?;
    let EntityType::LwPolyline(p) = entity else {
        return Ok(vec![identity::support(doc, h)?]);
    };
    if p.is_closed
        || p.normal != acadrust::Vector3::UNIT_Z
        || p.elevation != 0.
        || p.vertices.iter().any(|v| v.bulge != 0.)
    {
        return Err(invalid("expected straight open XY boundary"));
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for pair in p.vertices.windows(2) {
        let [a, b] = [&pair[0], &pair[1]].map(|v| Point::new(v.location.x, v.location.y));
        if !a.is_finite() || !b.is_finite() {
            return Err(invalid("nonfinite polyline support"));
        }
        if a != b && seen.insert(identity::edge(a, b)) {
            result.push(Line::new(a, b));
        }
    }
    Ok(result)
}

pub(super) fn on_segment(l: Line, p: Point) -> bool {
    let within = |x: f64, a: f64, b: f64| (a.min(b).next_down()..=a.max(b).next_up()).contains(&x);
    geometry::incident(l, p) && within(p.x, l.p0.x, l.p1.x) && within(p.y, l.p0.y, l.p1.y)
}

fn cycle(lines: &[Line]) -> Result<Vec<Point>, CadError> {
    let edges: Vec<_> = lines
        .iter()
        .map(|l| [geometry::coords(l.p0), geometry::coords(l.p1)])
        .collect();
    let ring: Vec<_> = geometry::supported_cycle(&edges)
        .map_err(invalid)?
        .into_iter()
        .map(|[x, y]| Point::new(x, y))
        .collect();
    for ((a, b), l) in pairs(&ring).zip(lines) {
        if !on_segment(*l, *a) || !on_segment(*l, *b) {
            return Err(invalid("HATCH corner outside support"));
        }
    }
    Ok(ring)
}

pub(super) fn resolve(
    original: &CadDocument,
    doc: &CadDocument,
    path: &BoundaryPath,
    v: &[Point],
) -> Result<(Vec<Point>, Vec<Point>), CadError> {
    identity::unique(path)?;
    let mut sources = Vec::new();
    for &h in &path.boundary_handles {
        let old = spans(original, h)?;
        let new = spans(doc, h)?;
        if old.len() != new.len() {
            return Err(invalid("polyline spans changed"));
        }
        crate::drawing::path::check_pairs(v.len(), sources.len().saturating_add(old.len()))
            .map_err(CadError::invalid_args)?;
        sources.extend(old.into_iter().zip(new).map(|(a, b)| (h, a, b)));
    }
    let mut used = BTreeSet::new();
    let mut old = Vec::new();
    let mut new = Vec::new();
    for (&a, &b) in pairs(v) {
        let mut hits = sources
            .iter()
            .filter(|(_, l, _)| on_segment(*l, a) && on_segment(*l, b));
        let &(h, x, y) = hits
            .next()
            .ok_or_else(|| invalid("no finite polyline support"))?;
        if hits.next().is_some() {
            return Err(invalid("ambiguous polyline support"));
        }
        used.insert(h);
        old.push(x);
        new.push(y);
    }
    if used.len() != path.boundary_handles.len() {
        return Err(invalid("unused polyline support"));
    }
    let before = cycle(&old)?;
    let after = cycle(&new)?;
    if !before
        .iter()
        .zip(v)
        .all(|(&a, &b)| identity::adjacent(a, b))
        || pairs(&before)
            .zip(pairs(&after))
            .any(|((a, b), (c, d))| (*b - *a).dot(*d - *c) <= 0.)
    {
        return Err(invalid("stale or reversed polyline loop"));
    }
    Ok((before, after))
}
