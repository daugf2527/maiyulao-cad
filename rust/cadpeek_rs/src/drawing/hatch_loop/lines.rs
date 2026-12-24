//! Match the stored directed edges to distinct supports, then intersect
//! successive finite lines. Source handle order is independent of edge order.
use super::super::{associative::Similarity, batch::Batch, snap};
use crate::CadError;
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath},
    CadDocument, EntityType, Handle, Vector2, Vector3,
};
use geo::{
    kernels::RobustKernel, Contains, Intersects, Kernel, LineString, Orientation, Point, Polygon,
    Relate, Validation,
};
use kurbo::{Line, Point as P};

fn invalid(reason: &'static str) -> CadError {
    CadError::invalid_args(reason)
}

pub(super) fn vertices(path: &BoundaryPath) -> Result<Vec<P>, CadError> {
    if let [BoundaryEdge::Polyline(p)] = path.edges.as_slice() {
        if p.is_closed && p.vertices.iter().all(|v| v.z == 0.) {
            return Ok(p.vertices.iter().copied().map(snap::xy).collect());
        }
        return Err(invalid("expected straight closed polyline"));
    }
    pairs(&path.edges)
        .map(|(edge, next)| match (edge, next) {
            (BoundaryEdge::Line(a), BoundaryEdge::Line(b)) if a.end == b.start => {
                Ok(P::new(a.start.x, a.start.y))
            }
            _ => Err(invalid("open or curved hatch edge")),
        })
        .collect()
}

pub(super) fn pairs<T>(v: &[T]) -> impl Iterator<Item = (&T, &T)> {
    v.iter().zip(v.iter().cycle().skip(1))
}

pub(super) fn polygon(v: &[P]) -> Result<Polygon, CadError> {
    if v.len() < 3 || pairs(v).any(|(a, b)| !a.is_finite() || a == b) {
        return Err(invalid("degenerate hatch loop"));
    }
    let ring: LineString = v.iter().copied().map(snap::coords).collect();
    let p = Polygon::new(ring, Vec::new());
    if !p.is_valid() {
        return Err(invalid("invalid or self-intersecting hatch loop"));
    }
    Ok(p)
}

// The saved intersection can be rounded to an adjacent floating-point
// coordinate. Test the support against the enclosure of that stored point.
// This tests the infinite support only. Check finite segment bounds separately.
pub(in crate::drawing) fn incident(l: Line, p: P) -> bool {
    let mut left = false;
    let mut right = false;
    for x in [p.x.next_down(), p.x.next_up()] {
        for y in [p.y.next_down(), p.y.next_up()] {
            match RobustKernel::orient2d(
                snap::coords(l.p0).into(),
                snap::coords(l.p1).into(),
                [x, y].into(),
            ) {
                Orientation::Collinear => return true,
                Orientation::Clockwise => right = true,
                Orientation::CounterClockwise => left = true,
            }
        }
    }
    left && right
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

fn support(doc: &CadDocument, h: Handle) -> Result<Line, CadError> {
    snap::line(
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

// A DWG support can repeat a corner while the hatch omits the zero-length
// span. Normalize only the comparison copy, never the stored vertex sequence.
fn comparison_ring(mut points: Vec<P>) -> Vec<P> {
    points.dedup();
    if points.len() > 1 && points.first() == points.last() {
        points.pop();
    }
    points
}

// The stored HATCH path may start at a different vertex, wind the other
// way, or have extra collinear vertices. Compare the actual regions.
pub(in crate::drawing) fn verify_supports(doc: &CadDocument, id: Handle) -> Result<(), CadError> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing associative HATCH"));
    };
    for path in &fill.paths {
        if path.flags.is_not_closed() {
            return Err(invalid("source hatch has an open loop"));
        }
        let &[h] = path.boundary_handles.as_slice() else {
            continue;
        };
        let Some(EntityType::LwPolyline(poly)) = doc.get_entity(h) else {
            continue;
        };
        if !poly.is_closed || poly.vertices.iter().any(|v| v.bulge != 0.) {
            continue;
        }
        let outline: Vec<_> = poly
            .vertices
            .iter()
            .map(|v| P::new(v.location.x, v.location.y))
            .collect();
        let outline = comparison_ring(outline);
        let ring = comparison_ring(vertices(path)?);
        let support = polygon(&outline)?;
        if ring != outline && !support.relate(&polygon(&ring)?).is_equal_topo() {
            return Err(CadError::invalid_args(format!(
                "HATCH {id} loop differs from closed LWPOLYLINE {h}"
            )));
        }
    }
    Ok(())
}

fn translated_or_clipped(
    original: &CadDocument,
    doc: &CadDocument,
    batch: &Batch,
    path: &mut BoundaryPath,
    v: &[P],
) -> Result<Vec<P>, CadError> {
    let next = match path.boundary_handles.as_slice() {
        [h] if matches!(original.get_entity(*h), Some(EntityType::LwPolyline(p))
            if p.is_closed && p.vertices.iter().all(|v| v.bulge == 0.)) =>
        {
            let Some(Similarity::Translate([dx, dy])) = batch.similarities.get(h) else {
                return Err(invalid("expected a translated polyline"));
            };
            v.iter().map(|p| P::new(p.x + dx, p.y + dy)).collect()
        }
        _ => reclip(original, doc, path, v)?,
    };
    write_vertices(path, &next)?;
    Ok(next)
}

fn reclip(
    original: &CadDocument,
    doc: &CadDocument,
    path: &BoundaryPath,
    v: &[P],
) -> Result<Vec<P>, CadError> {
    let sources = path
        .boundary_handles
        .iter()
        .map(|&h| Ok((h, support(original, h)?)))
        .collect::<Result<Vec<_>, CadError>>()?;
    let lines = match_chain(doc, &sources, pairs(v).map(|(&a, &b)| (a, b)))?;
    let edges: Vec<_> = lines
        .iter()
        .map(|l| [snap::coords(l.p0), snap::coords(l.p1)])
        .collect();
    let next: Vec<_> = crate::scene_ir::supported_cycle(&edges)
        .map_err(invalid)?
        .into_iter()
        .map(|[x, y]| P::new(x, y))
        .collect();
    for ((a, b), (c, d)) in pairs(v).zip(pairs(&next)) {
        if (*b - *a).dot(*d - *c) <= 0. {
            return Err(invalid("reversed hatch edge"));
        }
    }
    Ok(next)
}

fn write_vertices(path: &mut BoundaryPath, next: &[P]) -> Result<(), CadError> {
    if let [BoundaryEdge::Polyline(p)] = path.edges.as_mut_slice() {
        p.vertices = next.iter().map(|v| Vector3::new(v.x, v.y, 0.)).collect();
    } else {
        for (e, (a, b)) in path.edges.iter_mut().zip(pairs(next)) {
            let BoundaryEdge::Line(l) = e else {
                return Err(invalid("expected LINE edge"));
            };
            l.start = Vector2::new(a.x, a.y);
            l.end = Vector2::new(b.x, b.y);
        }
    }
    Ok(())
}

fn nested(a: &Polygon, b: &Polygon) -> Result<(bool, bool), CadError> {
    if a.exterior().intersects(b.exterior()) {
        return Err(invalid("intersecting hatch loops"));
    }
    Ok((a.contains(b), b.contains(a)))
}

pub(super) fn update(
    original: &CadDocument,
    doc: &CadDocument,
    batch: &Batch,
    paths: &mut [BoundaryPath],
    seeds: &[Vector2],
) -> Result<(), CadError> {
    let require_pick = paths.len() == 1;
    let mut rings = Vec::new();
    for path in paths {
        let v = vertices(path)?;
        let before = polygon(&v)?;
        let after = if path
            .boundary_handles
            .iter()
            .any(|h| batch.modified.contains(h))
        {
            polygon(&translated_or_clipped(original, doc, batch, path, &v)?)?
        } else {
            before.clone()
        };
        for (old, new) in &rings {
            if nested(&before, old)? != nested(&after, new)? {
                return Err(invalid("hatch loop containment changed"));
            }
        }
        for seed in seeds {
            let p = Point::new(seed.x, seed.y);
            if (require_pick && !before.contains(&p))
                || before.contains(&p) != after.contains(&p)
                || before.exterior().intersects(&p)
                || after.exterior().intersects(&p)
            {
                return Err(invalid("pick point crossed hatch boundary"));
            }
        }
        rings.push((before, after));
    }
    Ok(())
}
