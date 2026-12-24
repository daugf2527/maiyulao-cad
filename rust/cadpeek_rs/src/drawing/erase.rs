//! Explicit detachment of one support. Keep the current presentation and
//! retire the verified links. Never infer another support from proximity.
use super::{
    associative::{allows_boundary_reactor_locally, AssociativeHatchIndex},
    batch::{hex, Batch},
    dim_links,
};
use crate::{
    writeback::{self, references::VerifiedLinks},
    CadError,
};
use acadrust::{CadDocument, EntityType, Handle};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Policy {
    #[default]
    Reject,
    Detach,
}

#[derive(Default)]
pub(super) struct Detachment {
    frozen: Option<Handle>,
    pub objects: BTreeSet<Handle>,
}

pub(super) fn reactor(doc: &CadDocument, target: Handle) -> Result<Handle, String> {
    let e = doc.get_entity(target).ok_or("missing detach target")?;
    let [id] = e.common().reactors.as_slice() else {
        return Err("detach requires exactly one associative reactor".into());
    };
    if allows_boundary_reactor_locally(doc, target, *id)
        || (matches!(e, EntityType::Line(_)) && dim_links::references(doc, *id, target))
    {
        return Ok(*id);
    }
    Err(format!("unsupported association {id} on {target}"))
}

pub(super) fn reconcile(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &mut Batch,
    strict_dwg: bool,
) -> Result<(), CadError> {
    if (batch.relink.is_some() || batch.endpoint_edit.is_some())
        && (!strict_dwg || batch.changes.len() != 1)
    {
        return Err(CadError::invalid_args("linked support changes require a single strict DWG edit"));
    }
    let [action] = batch.actions.as_slice() else {
        return Ok(());
    };
    let Some(target) = action.detach_target() else {
        return Ok(());
    };
    let id = reactor(original, target).map_err(CadError::invalid_args)?;
    let moving_line = batch.deleted.is_empty()
        && batch.modified.contains(&target)
        && matches!(action.similarity(), Some(super::associative::Similarity::Translate(_)))
        && matches!(original.get_entity(target), Some(EntityType::Line(_)))
        && matches!(original.get_entity(id), Some(EntityType::Hatch(_)));
    if !strict_dwg || batch.changes.len() != 1 || !(batch.deleted.contains(&target) || moving_line) {
        return Err(CadError::invalid_args(
            "detach requires one strict DWG delete or boundary LINE move",
        ));
    }
    if matches!(original.get_entity(id), Some(EntityType::Hatch(_))) {
        freeze_hatch(original, working, batch, target, id)?;
    } else {
        freeze_dimension(original, working, batch, target, id)?;
    }
    batch.associations_updated = true;
    Ok(())
}

fn freeze_hatch(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &mut Batch,
    target: Handle,
    id: Handle,
) -> Result<(), CadError> {
    let invalid = || {
        CadError::invalid_args(format!(
            "cannot detach HATCH {id} with shared, open or unverified boundaries"
        ))
    };
    let index = AssociativeHatchIndex::build(original)?;
    let boundaries = index
        .verified_boundaries(original, id)
        .ok_or_else(invalid)?;
    let Some(EntityType::Hatch(h)) = working.get_entity_mut(id) else {
        return Err(invalid());
    };
    if !boundaries.contains(&target)
        || h.paths
            .iter()
            .any(|p| p.flags.is_not_closed() || p.edges.is_empty()
                || p.edges.iter().any(|e| matches!(e,
                    acadrust::entities::hatch::BoundaryEdge::Polyline(edge)
                    if !edge.is_closed || edge.vertices.len() < 2
                )))
        || !h.common.reactors.is_empty()
    {
        return Err(invalid());
    }
    // Keep every path, edge, seed, pattern and flag. Detaching a support
    // cannot leave a partially associated loop in a frozen hatch.
    h.is_associative = false;
    h.common.raw_record = None;
    for path in &mut h.paths {
        path.boundary_handles.clear();
    }
    for boundary in boundaries {
        let owners = index
            .boundary_to_hatches
            .get(&boundary)
            .ok_or_else(invalid)?;
        let e = original.get_entity(boundary).ok_or_else(invalid)?;
        if owners.len() != 1 || !owners.contains(&id) || e.common().reactors != [id] {
            return Err(invalid());
        }
        batch.retired_links.insert((id, boundary), "HATCH boundary");
        if !batch.deleted.contains(&boundary) {
            let c = working
                .get_entity_mut(boundary)
                .ok_or_else(invalid)?
                .common_mut();
            c.reactors.clear();
            c.raw_record = None;
            batch.modified.insert(boundary);
        }
    }
    batch.detach.frozen = Some(id);
    batch.detached_hatches.insert(id);
    batch.modified.insert(id);
    Ok(())
}

fn freeze_dimension(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &mut Batch,
    target: Handle,
    id: Handle,
) -> Result<(), CadError> {
    let invalid =
        || CadError::invalid_args(format!("cannot detach shared or constrained DIMASSOC {id}"));
    let data = dim_links::data(original, id).ok_or_else(invalid)?;
    let h = data.dimension;
    let mut mask = 0;
    for (i, slot) in data.references.iter().enumerate() {
        if slot.is_empty() {
            continue;
        }
        mask |= 1 << i;
        // A trailing last-point reference may have no handle. Every
        // actual support must be local and be the entity being erased.
        if slot[0].xrefs != [target]
            || slot.iter().any(|r| {
                r.class_name != "AcDbOsnapPointRef"
                    || !r.xref_paths.is_empty()
                    || !r.intersection_xref_paths.is_empty()
                    || !r.intersection_objects.is_empty()
                    || (!r.xrefs.is_empty() && r.xrefs != [target])
            })
        {
            return Err(invalid());
        }
    }
    let Some(EntityType::Dimension(dim)) = original.get_entity(h) else {
        return Err(invalid());
    };
    let c = &dim.base().common;
    let dict = c.xdictionary_handle.ok_or_else(invalid)?;
    if mask == 0
        || mask != data.associativity
        || c.owner_handle
            != original
                .get_entity(target)
                .ok_or_else(invalid)?
                .common()
                .owner_handle
        || original.layers.get(&c.layer).is_none_or(|l| l.is_locked())
        || [id, dict].iter().any(|&a| {
            original.object_xdata(a).is_some() || original.extension_dictionary_handle(a).is_some()
        })
    {
        return Err(invalid());
    }
    let common = working.get_entity_mut(h).ok_or_else(invalid)?.common_mut();
    common.xdictionary_handle = None;
    common.reactors.retain(|&r| r != id);
    common.raw_record = None;
    // dim_links::data proves the dimension owns this one-entry extension
    // dictionary and that the dictionary exclusively names this DIMASSOC.
    // Any extra incoming reference still fails the source graph check.
    for obj in [dict, id] {
        working.objects.remove(&obj).ok_or_else(invalid)?;
        batch.detach.objects.insert(obj);
    }
    batch.retired_links.extend([
        ((id, target), "DIMASSOC"),
        ((id, h), "DIMASSOC"),
        ((id, dict), "DIMASSOC"),
        ((dict, id), "dictionary"),
        ((h, dict), "extension_dictionary"),
        ((h, id), "reactor"),
    ]);
    batch.modified.insert(h);
    batch.detach.frozen = Some(h);
    Ok(())
}

pub(super) fn check_references(original: &CadDocument, batch: &Batch) -> Result<(), CadError> {
    let hatches = batch.propagated_hatches.keys().copied().collect();
    let links = VerifiedLinks {
        dimensions: &batch.dimension_edges,
        retired: &batch.retired_links,
    };
    if batch.detach.objects.is_empty() {
        return writeback::check_references_typed(
            original,
            &batch.deleted,
            &batch.modified,
            &hatches,
            links,
        );
    }
    let mut deleted = batch.deleted.clone();
    deleted.extend(&batch.detach.objects);
    let mut modified = batch.modified.clone();
    modified.extend(&batch.detach.objects);
    writeback::check_references_typed(original, &deleted, &modified, &hatches, links)
}

pub(super) fn verify(
    working: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), CadError> {
    if let Some(links) = &batch.relink {
        return links.verify(working, read, &batch.deleted);
    }
    let Some(frozen) = batch.detach.frozen else {
        return Ok(());
    };
    let invalid = || {
        CadError::lossy_write_refused(format!(
            "detached association changed on readback at {frozen}"
        ))
    };
    let mut erased = batch.deleted.clone();
    erased.extend(&batch.detach.objects);
    if erased
        .iter()
        .any(|h| read.get_entity(*h).is_some() || read.objects.contains_key(h))
    {
        return Err(invalid());
    }
    // Retired edges are exemptions only while reading the original.
    // No surviving reference to a removed handle may be serialized.
    writeback::check_references_typed(
        read,
        &erased,
        &erased,
        &HashSet::new(),
        VerifiedLinks {
            dimensions: &HashSet::new(),
            retired: &HashMap::new(),
        },
    )?;
    for &h in batch.modified.difference(&erased) {
        let a = working.get_entity(h).ok_or_else(invalid)?;
        let b = read.get_entity(h).ok_or_else(invalid)?;
        if a.common().reactors != b.common().reactors
            || a.common().xdictionary_handle != b.common().xdictionary_handle
            || !writeback::same_geometry_payload(a, b)
        {
            return Err(invalid());
        }
    }
    if let (Some(EntityType::Hatch(a)), Some(EntityType::Hatch(b))) =
        (working.get_entity(frozen), read.get_entity(frozen))
    {
        if a.paths != b.paths
            || b.is_associative
            || a.pattern != b.pattern
            || a.stored_pattern_origin() != b.stored_pattern_origin()
            || a.seed_points != b.seed_points
            || read
                .entities()
                .any(|e| e.common().reactors.contains(&frozen))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn report(batch: &Batch, response: &mut Value) {
    if let Some(h) = batch.detach.frozen {
        response["detached_association"] = json!({
            "handle_hex": hex(h),
            "etype": if batch.detached_hatches.contains(&h) { "HATCH" } else { "DIMENSION" },
            "removed_objects": batch.detach.objects.iter().copied().map(hex).collect::<Vec<_>>(),
        });
    }
}
