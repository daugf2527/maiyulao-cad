//! A pick-point HATCH may use only part of each supporting LINE. Resolve
//! the original rectangle by incidence, never by the order of the handles.
use super::{associative::Similarity, batch::Batch, snap};
use acadrust::{entities::hatch::BoundaryEdge, CadDocument, EntityType, Handle, Vector3};
use geo::{Contains, Point, Rect};
use kurbo::Line;
use std::collections::BTreeSet;

fn support(doc: &CadDocument, h: Handle) -> Result<Line, String> {
    snap::line(doc.get_entity(h).ok_or("missing hatch support")?)
}

fn covers(line: Line, a: Vector3, b: Vector3) -> bool {
    let (x, y) = (line.p0, line.p1);
    let between = |v: f64, l: f64, r: f64| (l.min(r)..=l.max(r)).contains(&v);
    [a, b]
        .iter()
        .all(|p| p.z == 0. && between(p.x, x.x, y.x) && between(p.y, x.y, y.y))
        && (x.x == y.x || x.y == y.y)
}

fn rectangle(v: &[Vector3]) -> Result<Rect, String> {
    let [a, b, c, d] = v else {
        return Err("expected four hatch vertices".into());
    };
    let rect = Rect::new(snap::coords(snap::xy(*a)), snap::coords(snap::xy(*c)));
    if !(rect.width() > 0. && rect.height() > 0.)
        || !((a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y)
            || (a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x))
    {
        return Err("expected a simple axis-aligned rectangle".into());
    }
    Ok(rect)
}

pub(super) fn rebuild(
    original: &CadDocument,
    doc: &mut CadDocument,
    batch: &Batch,
    id: Handle,
    handles: &BTreeSet<Handle>,
) -> Result<Vec<Vector3>, String> {
    let Some(EntityType::Hatch(old)) = original.get_entity(id) else {
        return Err("missing hatch".into());
    };
    let [path] = old.paths.as_slice() else {
        return Err("multiple loops".into());
    };
    let [BoundaryEdge::Polyline(poly)] = path.edges.as_slice() else {
        return Err("expected polyline loop".into());
    };
    if handles.len() != 4
        || path.boundary_handles.len() != 4
        || !poly.is_closed
        || batch.modified.contains(&id)
        || handles.iter().any(|h| {
            batch.modified.contains(h)
                && (batch.touch_count(*h) != 1
                    || !matches!(batch.similarities.get(h), Some(Similarity::Translate(_))))
        })
    {
        return Err("expected only LINE translations".into());
    }
    let v = &poly.vertices;
    let before = rectangle(v)?;
    let mut remaining = handles.clone();
    let mut lines = Vec::new();
    for (a, b) in v.iter().zip(v.iter().cycle().skip(1)) {
        let mut found = None;
        for &h in handles {
            if covers(support(original, h)?, *a, *b) && found.replace(h).is_some() {
                return Err("ambiguous boundary".into());
            }
        }
        let h = found.ok_or("no supporting LINE")?;
        if !remaining.remove(&h) {
            return Err("repeated boundary".into());
        }
        lines.push(support(doc, h)?);
    }
    let mut next = Vec::new();
    for (i, &line) in lines.iter().enumerate() {
        let prev = lines[(i + lines.len() - 1) % lines.len()];
        let p = snap::hit(prev, line)?.ok_or("open hatch boundary")?;
        // Each coordinate comes directly from its axis-aligned support.
        let (vertical, horizontal) = if line.p0.x == line.p1.x {
            (line, prev)
        } else {
            (prev, line)
        };
        if !p.is_finite() {
            return Err("non-finite intersection".into());
        }
        next.push(Vector3::new(vertical.p0.x, horizontal.p0.y, 0.));
    }
    let after = rectangle(&next)?;
    for i in 0..v.len() {
        let j = (i + 1) % v.len();
        if (v[j] - v[i]).dot(&(next[j] - next[i])) <= 0. || !covers(lines[i], next[i], next[j]) {
            return Err("crossed or detached boundary".into());
        }
    }
    for s in &old.seed_points {
        let seed = Point::new(s.x, s.y);
        if !before.contains(&seed) || !after.contains(&seed) {
            return Err("seed outside hatch".into());
        }
    }
    if *v != next {
        let Some(EntityType::Hatch(h)) = doc.get_entity_mut(id) else {
            return Err("lost hatch".into());
        };
        let [BoundaryEdge::Polyline(poly)] = h.paths[0].edges.as_mut_slice() else {
            return Err("lost loop".into());
        };
        poly.vertices.clone_from(&next);
        h.common.raw_record = None;
    }
    Ok(next)
}
