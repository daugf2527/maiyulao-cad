//! A straight HATCH edge must have one exact source segment. Stored handle
//! order is independent of path winding, including at the cyclic seam.
use super::{
    identity::{ordered, region},
    lines::{pairs, vertices},
};
use crate::{drawing::relink::Partition, CadError};
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, LineEdge},
    CadDocument, EntityType, Handle, Vector2, Vector3,
};
use geo::Relate;
use kurbo::Line;

pub(in crate::drawing) fn segments(path: &BoundaryPath) -> Result<Vec<Line>, CadError> {
    if let [BoundaryEdge::Polyline(_)] = path.edges.as_slice() {
        return Ok(pairs(&vertices(path)?)
            .map(|(&a, &b)| Line::new(a, b))
            .collect());
    }
    path.edges
        .iter()
        .map(|edge| match edge {
            BoundaryEdge::Line(line) => Ok(Line::new(
                (line.start.x, line.start.y),
                (line.end.x, line.end.y),
            )),
            _ => Err(CadError::invalid_args("expected straight HATCH edges")),
        })
        .collect()
}

// No relationship is retired until the original path has exactly one
// directed segment for each of its existing supports.
pub(in crate::drawing) fn verify_line_paths(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
) -> Result<geo::Polygon, CadError> {
    super::verify_supports(doc, id)?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(CadError::invalid_args("missing HATCH"));
    };
    let mut matched = None;
    for path in &fill.paths {
        if !path.boundary_handles.contains(&target) {
            continue;
        }
        let edges = segments(path)?;
        let handles = ordered(doc, path, &edges, None)?;
        let line = handles
            .iter()
            .zip(&edges)
            .find_map(|(&h, &l)| (h == target).then_some(l))
            .ok_or_else(|| CadError::invalid_args("missing HATCH support"))?;
        if matched.replace(region(&edges, line)?).is_some() {
            return Err(CadError::invalid_args("repeated HATCH support"));
        }
    }
    matched.ok_or_else(|| CadError::invalid_args("missing HATCH boundary reference"))
}

fn rewrite(doc: &CadDocument, path: &mut BoundaryPath, p: Partition) -> Result<(), CadError> {
    let mut edges = segments(path)?;
    let old = region(&edges, p.whole)?;
    let handles = ordered(doc, path, &edges, Some(p))?;
    let refs = &mut path.boundary_handles;
    if p.split {
        let i = handles
            .iter()
            .position(|&h| h == p.first)
            .ok_or_else(|| CadError::invalid_args("unmatched LINE"))?;
        let index = refs
            .iter()
            .position(|&h| h == p.first)
            .ok_or_else(|| CadError::invalid_args("unmatched HATCH handle"))?;
        let original = edges[i];
        refs.insert(index + usize::from(original.p0 == p.whole.p0), p.second);
        edges[i].p1 = p.cut;
        edges.insert(i + 1, Line::new(p.cut, original.p1));
    } else {
        let i = pairs(&handles)
            .position(|(&a, &b)| [a, b] == [p.first, p.second] || [a, b] == [p.second, p.first])
            .ok_or_else(|| CadError::invalid_args("HATCH segments are not adjacent"))?;
        let joint = (i + 1) % edges.len();
        if edges[i].p1 != p.cut || edges[joint].p0 != p.cut {
            return Err(CadError::invalid_args("ambiguous HATCH junction"));
        }
        edges[i].p1 = edges[joint].p1;
        edges.remove(joint);
        refs.retain(|&h| h != p.second);
    }
    store_region(path, edges, old, p.whole)
}

/// Substitute a nominated support chain in path traversal order. The stored
/// reference slot need not have the same index as the geometric edge.
pub(in crate::drawing) fn replace_support(
    doc: &CadDocument,
    path: &mut BoundaryPath,
    old: Handle,
    chain: &[Handle],
) -> Result<(), CadError> {
    let bad = || CadError::invalid_args("missing HATCH replacement");
    let slot = path
        .boundary_handles
        .iter()
        .position(|&h| h == old)
        .ok_or_else(bad)?;
    if let &[single] = chain {
        path.boundary_handles[slot] = single;
        return Ok(());
    }
    let mut edges = segments(path)?;
    let i = ordered(doc, path, &edges, None)?
        .iter()
        .position(|&h| h == old)
        .ok_or_else(bad)?;
    let whole = edges[i];
    let original = region(&edges, whole)?;
    let mut pieces = chain
        .iter()
        .map(|&h| Ok((h, super::identity::support(doc, h)?)))
        .collect::<Result<Vec<_>, CadError>>()?;
    if pieces.first().ok_or_else(bad)?.1.p0 != whole.p0 {
        pieces.reverse();
        for (_, span) in &mut pieces {
            *span = span.reversed();
        }
    }
    path.boundary_handles
        .splice(slot..=slot, pieces.iter().map(|&(h, _)| h));
    edges.splice(i..=i, pieces.into_iter().map(|(_, span)| span));
    ordered(doc, path, &edges, None)?;
    store_region(path, edges, original, whole)
}

pub(in crate::drawing) fn store_region(
    path: &mut BoundaryPath,
    edges: Vec<Line>,
    old: geo::Polygon,
    whole: Line,
) -> Result<(), CadError> {
    if !old.relate(&region(&edges, whole)?).is_equal_topo() {
        return Err(CadError::invalid_args("HATCH region changed"));
    }
    if let [BoundaryEdge::Polyline(poly)] = path.edges.as_mut_slice() {
        poly.vertices = edges
            .iter()
            .map(|l| Vector3::new(l.p0.x, l.p0.y, 0.))
            .collect();
    } else {
        path.edges = edges
            .into_iter()
            .map(|line| {
                BoundaryEdge::Line(LineEdge {
                    start: Vector2::new(line.p0.x, line.p0.y),
                    end: Vector2::new(line.p1.x, line.p1.y),
                })
            })
            .collect();
    }
    Ok(())
}

pub(in crate::drawing) fn repartition(
    doc: &mut CadDocument,
    id: Handle,
    p: Partition,
) -> Result<(), CadError> {
    super::verify_supports(doc, id)?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(CadError::invalid_args("missing HATCH"));
    };
    let mut paths = fill.paths.clone();
    for path in &mut paths {
        let a = path.boundary_handles.contains(&p.first);
        if !p.split && a != path.boundary_handles.contains(&p.second) {
            return Err(CadError::invalid_args("LINEs serve different HATCH loops"));
        }
        if a {
            rewrite(doc, path, p)?;
        }
    }
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(CadError::runtime("lost HATCH"));
    };
    fill.paths = paths;
    fill.common.raw_record = None;
    Ok(())
}
