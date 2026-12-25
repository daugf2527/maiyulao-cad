//! Preserve an opaque perpendicular/apparent-intersection chain only when
//! its complete input and output objects stay untouched. No snap is solved.
use super::{
    dim_links, geometry, BTreeSet, CadDocument, CadError, EntityType, Handle, HashSet, Links,
};
use acadrust::{entities::Dimension, Vector3};

// DXF DIMASSOC group 72.
const PERPENDICULAR: u8 = 8;
const APPARENT_INTERSECTION: u8 = 11;

fn sources(doc: &CadDocument, id: Handle) -> Option<[Handle; 3]> {
    let data = dim_links::data(doc, id)?;
    let [first, second, a, b] = &data.references;
    let [foot, previous] = second.as_slice() else {
        return None;
    };
    let EntityType::Dimension(dim) = doc.get_entity(data.dimension)? else {
        return None;
    };
    let base = dim.base();
    if data.associativity != 1 << 1
        || !first.is_empty()
        || !a.is_empty()
        || !b.is_empty()
        || !matches!(dim.as_ref(), Dimension::Linear(_) | Dimension::Aligned(_))
        || base.common.reactors != [id]
        || base.common.owner_handle != doc.block_records.get("*Model_Space")?.handle
        || foot.osnap_type != PERPENDICULAR
        || !foot.has_last_point_reference
        || !foot.intersection_objects.is_empty()
        || foot.intersection_subent_type != 0
        || foot.intersection_gs_marker != 0
        || previous.osnap_type != APPARENT_INTERSECTION
        || previous.has_last_point_reference
        || previous.intersection_subent_type != dim_links::EDGE
        || previous.intersection_gs_marker != 0
    {
        return None;
    }
    for r in second {
        if r.class_name != "AcDbOsnapPointRef"
            || !r.xref_paths.is_empty()
            || !r.intersection_xref_paths.is_empty()
            || r.main_subent_type != dim_links::EDGE
            || r.main_gs_marker != 0
            || r.osnap_point != Vector3::ZERO
            || !r.osnap_distance.is_finite()
        {
            return None;
        }
    }
    let ([x], [y], [z]) = (
        foot.xrefs.as_slice(),
        previous.xrefs.as_slice(),
        previous.intersection_objects.as_slice(),
    ) else {
        return None;
    };
    if x == y || x == z || y == z {
        return None;
    }
    let handles = [*x, *y, *z];
    for h in handles {
        let line = doc.get_entity(h)?;
        geometry::line(line).ok()?;
        let c = line.common();
        if c.owner_handle != base.common.owner_handle
            || c.reactors.iter().filter(|&&other| other == id).count() != 1
        {
            return None;
        }
    }
    Some(handles)
}

pub(super) fn add_snaps(
    doc: &CadDocument,
    chains: &BTreeSet<Handle>,
    snaps: &mut HashSet<(Handle, Handle)>,
) -> Result<(), String> {
    if chains.is_empty() {
        return Ok(());
    }
    for &id in chains {
        let edges = sources(doc, id).ok_or_else(|| format!("invalid stationary DIMASSOC {id}"))?;
        snaps.extend(edges.map(|h| (id, h)));
    }
    // An extra reactor outside the HATCH would otherwise escape local checks.
    for e in doc.entities() {
        let c = e.common();
        for &id in &c.reactors {
            if chains.contains(&id)
                && !dim_links::references(doc, id, c.handle)
                && !dim_links::data(doc, id).is_some_and(|d| d.dimension == c.handle)
            {
                return Err(format!(
                    "unexpected stationary DIMASSOC {id} on {}",
                    c.handle
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn verify(
    links: &Links,
    original: &CadDocument,
    work: &CadDocument,
    read: &CadDocument,
) -> Result<(), CadError> {
    if links.chains.is_empty() {
        return Ok(());
    }
    let bad = || CadError::lossy_write_refused("frozen DIMASSOC or display changed");
    for doc in [original, work] {
        add_snaps(doc, &links.chains, &mut HashSet::new()).map_err(|_| bad())?;
    }
    // The readback index also runs add_snaps, including the reverse scan.
    let changed: HashSet<_> = links.lines.iter().copied().collect();
    for &id in &links.chains {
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
                doc.objects.get(&id) != original.objects.get(&id)
                    || doc.objects.get(&dict) != original.objects.get(&dict)
                    || doc.block_records.get(name) != Some(block)
            })
        {
            return Err(bad());
        }
        let mut members = HashSet::new();
        for &h in &block.entity_handles {
            if !members.insert(h)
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
        members.insert(d.dimension);
        members.extend(d.references.iter().flatten().flat_map(dim_links::supports));
        for h in members {
            let e = original.get_entity(h).ok_or_else(bad)?;
            if changed.contains(&h)
                || work.get_entity(h) != Some(e)
                || read.get_entity(h) != Some(e)
            {
                return Err(bad());
            }
        }
    }
    Ok(())
}
