//! One schedule for both edit front ends. Explicit support surgery has
//! already produced the final segments on the isolated working copy.
//! Resolve each dependent once, then check all incoming edges against the
//! original document. Only the returned batch may enter writeback.
use super::{
    affected, propagate_hatches, touches_any_hatch, verify_hatches, AssociativeHatchIndex,
};
use crate::{
    drawing::{batch::Batch, dim_links, erase, leaders},
    writeback::{self, references::VerifiedLinks},
    CadError,
};
use acadrust::{CadDocument, Handle};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

struct Plan {
    dimensions: dim_links::Plan,
    hatches: BTreeMap<Handle, BTreeSet<Handle>>,
}

impl Plan {
    fn collect(original: &CadDocument, batch: &Batch) -> Result<Self, CadError> {
        let dimensions = dim_links::Plan::collect(original, batch)?;
        let mut hatches = BTreeMap::new();
        // Partition, rebind, repair and reconnect already own their paths.
        // Reconnect still needs DIMASSOC updates on all changed neighbours.
        if batch.relink.is_none()
            && batch.detached_hatches.is_empty()
            && touches_any_hatch(
                original,
                batch.modified.iter().chain(&batch.deleted).copied(),
            )
        {
            let index = AssociativeHatchIndex::build(original)?;
            for id in affected(original, batch, &index) {
                let boundaries = index.verified_boundaries(original, id).ok_or_else(|| {
                    CadError::invalid_args(format!(
                        "associative HATCH {:X} has non-reciprocal, locked or externally constrained boundary links",
                        id.value()
                    ))
                })?;
                if batch.deleted.contains(&id)
                    || boundaries.iter().any(|h| batch.deleted.contains(h))
                {
                    return Err(CadError::invalid_args(format!(
                        "cannot delete associative HATCH {:X} or its boundary entities",
                        id.value()
                    )));
                }
                hatches.insert(id, boundaries);
            }
        }
        Ok(Self {
            dimensions,
            hatches,
        })
    }
}

pub(in crate::drawing) fn reconcile_and_propagate(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &mut Batch,
    strict_dwg: bool,
) -> Result<(), CadError> {
    erase::reconcile(original, working, batch, strict_dwg)?;
    let plan = Plan::collect(original, batch)?;
    plan.dimensions.propagate(original, working, batch)?;
    propagate_hatches(original, working, batch, plan.hatches)?;
    check_references(original, batch)?;
    batch.record_geometry_kept(original);
    super::created::reconcile(original, working, batch)
}

pub(in crate::drawing) fn verify_readback(
    original: &CadDocument,
    working: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), CadError> {
    writeback::verify_contexts(original, read, &batch.modified)?;
    dim_links::verify(original, working, read, batch)?;
    verify_hatches(original, working, read, batch)?;
    batch.new_hatches.verify(working, read)?;
    if let Some(links) = &batch.relink {
        links.verify(original, working, read)?;
    }
    erase::verify(working, read, batch)?;
    leaders::verify(working, read, batch)?;
    if batch.deleted.is_empty() && batch.detach.objects.is_empty() {
        return Ok(());
    }
    // Retired edges are exemptions on the source only. Also check an
    // ordinary delete, including in a mixed move/delete transaction.
    let mut erased = batch.deleted.clone();
    erased.extend(&batch.detach.objects);
    if erased
        .iter()
        .any(|h| read.get_entity(*h).is_some() || read.objects.contains_key(h))
    {
        return Err(CadError::lossy_write_refused(
            "deleted handle survived readback",
        ));
    }
    writeback::check_references_typed(
        read,
        &erased,
        &erased,
        &HashSet::new(),
        VerifiedLinks {
            dimensions: &HashSet::new(),
            retired: &HashMap::new(),
        },
    )
}

pub(in crate::drawing) fn check_references(original: &CadDocument, batch: &Batch) -> Result<(), CadError> {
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
