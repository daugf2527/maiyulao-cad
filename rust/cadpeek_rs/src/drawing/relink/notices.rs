//! A legacy LINE may still notify a DIMASSOC after its two witnesses
//! were reassigned. Preserve the entire notification graph unchanged.
//! This proof never grants permission to drive or migrate a dimension.
use super::{
    dim_links, geometry, BTreeSet, CadDocument, CadError, EntityType, Handle, HashSet, Links,
};
use acadrust::{objects::DimensionOsnap, Vector3};

const PERPENDICULAR: u8 = 8; // DXF group 72

// A start point followed by its perpendicular projection onto a second
// LINE. Both slots name their real sources, including the previous point.
pub(super) fn sources(doc: &CadDocument, id: Handle) -> Option<[Handle; 2]> {
    let data = dim_links::data(doc, id)?;
    let [first, second, a, b] = &data.references;
    let ([start], [foot, previous]) = (first.as_slice(), second.as_slice()) else {
        return None;
    };
    let EntityType::Dimension(dim) = doc.get_entity(data.dimension)? else {
        return None;
    };
    let c = &dim.base().common;
    let points = dim_links::witnesses(dim).ok()?;
    if data.associativity != 3
        || !a.is_empty()
        || !b.is_empty()
        || points.len() != 2
        || c.reactors != [id]
        || c.owner_handle != doc.block_records.get("*Model_Space")?.handle
        || start != previous
        || start.has_last_point_reference
        || !foot.has_last_point_reference
        || start.osnap_type != DimensionOsnap::Start.osnap_type()
        || foot.osnap_type != PERPENDICULAR
    {
        return None;
    }
    let ([x], [y]) = (start.xrefs.as_slice(), foot.xrefs.as_slice()) else {
        return None;
    };
    if x == y {
        return None;
    }
    for r in [start, foot] {
        if r.class_name != "AcDbOsnapPointRef"
            || r.main_subent_type != dim_links::EDGE
            || r.main_gs_marker != 0
            || !r.xref_paths.is_empty()
            || !r.intersection_xref_paths.is_empty()
            || !r.intersection_objects.is_empty()
            || r.intersection_subent_type != 0
            || r.intersection_gs_marker != 0
            || r.osnap_distance != 0.
        {
            return None;
        }
    }
    let source = |h| {
        let e = doc.get_entity(h)?;
        let common = e.common();
        if common.owner_handle != c.owner_handle
            || common.reactors.iter().filter(|&&r| r == id).count() != 1
        {
            return None;
        }
        geometry::line(e).ok()
    };
    let (first, second) = (source(*x)?, source(*y)?);
    let origin = |l: kurbo::Line| Vector3::new(l.p0.x, l.p0.y, 0.);
    // The stored perpendicular witness may round to the next representable
    // normal coordinate. The along-axis coordinate has to match exactly.
    let foot_matches = |p: Vector3| {
        let adjacent = |a: f64, b: f64| (a.next_down()..=a.next_up()).contains(&b);
        p.z == 0.
            && if second.p0.y == second.p1.y {
                first.p0.x == second.p0.x && p.x == second.p0.x && adjacent(second.p0.y, p.y)
            } else {
                second.p0.x == second.p1.x
                    && first.p0.y == second.p0.y
                    && p.y == second.p0.y
                    && adjacent(second.p0.x, p.x)
            }
    };
    if start.osnap_point != origin(first)
        || points[0] != origin(first)
        || !foot_matches(foot.osnap_point)
        || !foot_matches(points[1])
        || first.p0 == second.p0
    {
        return None;
    }
    Some([*x, *y])
}

fn incoming(
    doc: &CadDocument,
    ids: &HashSet<Handle>,
) -> Result<Vec<(Handle, Handle, String)>, CadError> {
    let mut edges = Vec::new();
    crate::writeback::references::visit_typed(doc, &HashSet::new(), ids, |owner, target, kind| {
        if ids.contains(&target) {
            edges.push((owner, target, kind.to_owned()));
        }
        Ok(())
    })?;
    for e in doc
        .block_records
        .iter()
        .flat_map(|b| [b.block_entity_handle, b.block_end_handle])
        .filter_map(|h| doc.get_entity(h))
    {
        for &r in &e.common().reactors {
            if ids.contains(&r) {
                edges.push((e.common().handle, r, "reactor".to_owned()));
            }
        }
    }
    edges.sort_unstable();
    Ok(edges)
}

pub(super) fn verify(
    links: &Links,
    original: &CadDocument,
    work: &CadDocument,
    read: &CadDocument,
) -> Result<(), CadError> {
    if links.notices.is_empty() {
        return Ok(());
    }
    let bad = || CadError::lossy_write_refused("changed legacy DIMASSOC notification or display");
    let changed: HashSet<_> = links.lines.iter().copied().collect();
    let ids: BTreeSet<_> = links.notices.iter().map(|&(id, _)| id).collect();
    let mut targets = HashSet::new();
    let mut frozen = HashSet::new();
    for id in ids {
        let source = sources(original, id).ok_or_else(bad)?;
        let d = dim_links::data(original, id).ok_or_else(bad)?;
        let Some(EntityType::Dimension(dim)) = original.get_entity(d.dimension) else {
            return Err(bad());
        };
        let name = &dim.base().block_name;
        let dict = dim.base().common.xdictionary_handle.ok_or_else(bad)?;
        let block = original.block_records.get(name).ok_or_else(bad)?;
        if links.dimensions.contains(&id)
            || !block.is_anonymous()
            || !name.starts_with("*D")
            || block.entity_handles.is_empty()
            || [work, read].iter().any(|doc| {
                sources(doc, id) != Some(source)
                    || doc.objects.get(&id) != original.objects.get(&id)
                    || doc.objects.get(&dict) != original.objects.get(&dict)
                    || doc.block_records.get(name) != Some(block)
            })
        {
            return Err(bad());
        }
        targets.extend([id, dict, block.handle, d.dimension]);
        for &h in &block.entity_handles {
            if !frozen.insert(h)
                || original
                    .get_entity(h)
                    .ok_or_else(bad)?
                    .common()
                    .owner_handle
                    != block.handle
            {
                return Err(bad());
            }
        }
        frozen.extend(source);
        frozen.insert(d.dimension);
    }
    for h in frozen {
        targets.insert(h);
        let e = original.get_entity(h).ok_or_else(bad)?;
        if changed.contains(&h) || work.get_entity(h) != Some(e) || read.get_entity(h) != Some(e) {
            return Err(bad());
        }
    }
    for &(id, h) in &links.notices {
        let base = original.get_entity(h).ok_or_else(bad)?.common();
        if !changed.contains(&h)
            || base.reactors.iter().filter(|&&r| r == id).count() != 1
            || [work, read].iter().any(|doc| {
                doc.get_entity(h)
                    .is_none_or(|e| e.common().reactors != base.reactors)
            })
        {
            return Err(bad());
        }
    }
    let before = incoming(original, &targets)?;
    if incoming(work, &targets)? != before || incoming(read, &targets)? != before {
        return Err(bad());
    }
    Ok(())
}
