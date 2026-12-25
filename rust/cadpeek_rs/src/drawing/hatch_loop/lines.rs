//! Match the stored directed edges to distinct supports, then intersect
//! successive finite lines. Source handle order is independent of edge order.
use super::super::{associative::Similarity, batch::Batch, geometry};
use super::identity::{match_chain, support, validate_seeds};
use crate::CadError;
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath},
    CadDocument, EntityType, Handle, Vector2, Vector3,
};
use geo::{Contains, Intersects, LineString, Polygon, Relate, Validation};
use kurbo::Point as P;

fn invalid(reason: &'static str) -> CadError {
    CadError::invalid_args(reason)
}

pub(super) fn vertices(path: &BoundaryPath) -> Result<Vec<P>, CadError> {
    if let [BoundaryEdge::Polyline(p)] = path.edges.as_slice() {
        if p.is_closed && p.vertices.iter().all(|v| v.z == 0.) {
            return Ok(p.vertices.iter().copied().map(geometry::xy).collect());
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
    let ring: LineString = v.iter().copied().map(geometry::coords).collect();
    let p = Polygon::new(ring, Vec::new());
    if !p.is_valid() {
        return Err(invalid("invalid or self-intersecting hatch loop"));
    }
    Ok(p)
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
        .map(|l| [geometry::coords(l.p0), geometry::coords(l.p1)])
        .collect();
    let next: Vec<_> = geometry::supported_cycle(&edges)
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

pub(super) fn nested(a: &Polygon, b: &Polygon) -> Result<(bool, bool), CadError> {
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
    let mut rings: Vec<(Polygon, Polygon, bool)> = Vec::new();
    for path in paths {
        let v = vertices(path)?;
        let stored = polygon(&v)?;
        let open = path.boundary_handles.iter().any(
            |&h| matches!(original.get_entity(h), Some(EntityType::LwPolyline(p)) if !p.is_closed),
        );
        let (before, after) = if open {
            super::validate_path(path)?;
            let (old, next) = super::polyline::resolve(original, doc, path, &v)?;
            let before = polygon(&old)?;
            let after = polygon(&next)?;
            validate_seeds(Some(&stored), &before, seeds, require_pick)?;
            if path
                .boundary_handles
                .iter()
                .any(|h| batch.modified.contains(h))
            {
                write_vertices(path, &next)?;
            }
            (before, after)
        } else if path
            .boundary_handles
            .iter()
            .any(|h| batch.modified.contains(h))
        {
            (
                stored,
                polygon(&translated_or_clipped(original, doc, batch, path, &v)?)?,
            )
        } else {
            (stored.clone(), stored)
        };
        for (old, new, other_open) in &rings {
            if open
                && *other_open
                && before.relate(old).is_touches()
                && before.relate(old) == after.relate(new)
            {
                continue;
            }
            if nested(&before, old)? != nested(&after, new)? {
                return Err(invalid("hatch loop containment changed"));
            }
        }
        validate_seeds(Some(&before), &after, seeds, require_pick)?;
        rings.push((before, after, open));
    }
    Ok(())
}
