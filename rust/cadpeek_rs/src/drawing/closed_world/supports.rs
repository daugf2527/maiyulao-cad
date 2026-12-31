//! Evidence specific to a single strict edit. Geometry alone does not
//! distinguish two coincident supports or expose a reference-only change.
use super::{handle, Batch, Resolved};
use crate::{drawing::geometry, CadError};
use acadrust::{CadDocument, EntityType, Handle};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Supports {
    pub references: BTreeSet<Handle>,
    /// Texts whose only change is the link to a deleted LEADER. The batch may hold
    /// other edits, which are checked as usual.
    pub released: BTreeSet<Handle>,
    pub subdivided: BTreeSet<Handle>,
    pub merged: Option<Handle>,
    pub reconnected: BTreeSet<Handle>,
    coincident: BTreeSet<(Handle, Handle)>,
}

impl Resolved {
    // Called only after the staged links, display and untouched objects
    // have passed their independent transaction checks.
    pub(in crate::drawing) fn observe(
        &mut self,
        original: &CadDocument,
        read: &CadDocument,
        batch: &Batch,
    ) -> Result<(), CadError> {
        if let Some(links) = &batch.relink {
            self.supports.references = links.reference_changes(original, read)?;
            self.supports.subdivided = links.subdivided_hatches();
            self.supports.merged = links.merged_hatch();
            self.supports.reconnected.clone_from(&batch.reconnected);
        }
        self.supports
            .references
            .extend(&batch.new_hatches.references);
        self.supports.released = crate::drawing::leaders::released(original, read, batch);
        for &h in batch.endpoint_edit.iter().chain(&batch.sequence_cuts) {
            if !batch.deleted.contains(&h) && original.get_entity(h).is_some() {
                self.supports.observe_cut(original, read, h)?;
            }
        }
        Ok(())
    }
}

impl Supports {
    fn observe_cut(
        &mut self,
        original: &CadDocument,
        read: &CadDocument,
        h: Handle,
    ) -> Result<(), CadError> {
        let bad = || CadError::closed_world_unverified("missing edited LINE");
        let edited = read.get_entity(h).ok_or_else(bad)?;
        let line = geometry::line(edited).map_err(|_| bad())?;
        for entity in read.entities() {
            let EntityType::Line(_) = entity else {
                continue;
            };
            let c = entity.common();
            if c.handle == h
                || c.owner_handle != edited.common().owner_handle
                || c.layer != edited.common().layer
            {
                continue;
            }
            if geometry::line(entity).is_ok_and(|l| l == line || l == line.reversed())
                && original.get_entity(c.handle) == Some(entity)
            {
                self.coincident.insert((h, c.handle));
            }
        }
        Ok(())
    }

    pub(super) fn destination(&self, item: &crate::topology::DiffItem) -> String {
        // An unchanged duplicate can consume the edited geometry during
        // spatial matching. Require the exact source handle on the diff row.
        if let Some(old) = &item.source_handle {
            if item.entity_type == "LINE"
                && handle(old)
                    .ok()
                    .zip(handle(&item.handle).ok())
                    .is_some_and(|pair| self.coincident.contains(&pair))
            {
                return old.clone();
            }
        }
        item.handle.clone()
    }
}
