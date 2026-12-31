//! Only an outer interval can be removed without changing support identity.
//! A named neighbour may drive a hatch to the independently computed endpoint.
use super::{cut, handle, line, Batch, CadDocument, Command, EntityType, Handle};
use crate::drawing::{dim_links, relink};
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) struct Support {
    h: Handle,
    before: kurbo::Line,
    reconnect: Option<(Handle, EntityType)>,
    cutters: BTreeSet<Handle>,
}

pub(super) fn prepare(
    doc: &CadDocument,
    batch: &mut Batch,
    cmd: &Command,
    driver: Option<Value>,
) -> Result<Support, String> {
    let (key, edges) = match cmd {
        Command::Trim {
            handle_hex,
            against,
            ..
        } => (handle_hex, against.as_slice()),
        Command::Extend { handle_hex, to, .. } => (handle_hex, std::slice::from_ref(to)),
        _ => return Err("expected trim or extend".into()),
    };
    cut::check_cutters(edges)?;
    let h = handle(key)?;
    let mut cutters = BTreeSet::new();
    for edge in edges {
        let boundary = batch.source(doc, edge)?;
        line(boundary)?;
        let id = boundary.common().handle;
        if id == h || !cutters.insert(id) {
            return Err("expected distinct cutting edges separate from target".into());
        }
    }
    let (_, before) = relink::source(doc, h)?;
    let entity = doc.get_entity(h).ok_or("missing LINE")?;
    let ids = &entity.common().reactors;
    if ids.is_empty() {
        return Err("preserve needs a dimensioned LINE".into());
    }
    let reconnect = if let Some(raw) = driver {
        let id = batch.reference(raw.as_str().ok_or("expected reconnect_handle string")?)?;
        if id == h
            || !ids
                .iter()
                .any(|&r| matches!(doc.get_entity(r), Some(EntityType::Hatch(_))))
        {
            return Err("expected a different driver on an associated HATCH".into());
        }
        Some((id, entity.clone()))
    } else {
        for &id in ids {
            if !dim_links::references(doc, id, h) {
                return Err("expected only direct DIMASSOC endpoints".into());
            }
            relink::endpoints::validate(doc, id)?;
        }
        None
    };
    batch.endpoint_edit = Some(h);
    Ok(Support {
        h,
        before,
        reconnect,
        cutters,
    })
}

impl Support {
    pub(super) fn finish(
        self,
        doc: &mut CadDocument,
        batch: &mut Batch,
        handles: &[Handle],
        result: &mut Value,
    ) -> Result<(), String> {
        let h = self.h;
        let after = line(doc.get_entity(h).ok_or("lost endpoint support")?)?;
        let before = self.before;
        if handles != [h] || (before.p0 == after.p0) == (before.p1 == after.p1) {
            return Err("expected exactly one changed LINE endpoint".into());
        }
        let Some((driver, original)) = self.reconnect else {
            return Ok(());
        };
        let (old, new) = if before.p0 == after.p0 {
            (before.p1, after.p1)
        } else {
            (before.p0, after.p0)
        };
        let (_, wall) = relink::source(doc, driver)?;
        if ![wall.p0, wall.p1].contains(&old) {
            return Err("driver must meet the edited endpoint".into());
        }
        // Solve on the intact loop. A successful wall move alone does not
        // prove it reached this support, or that it left the cutters fixed.
        *doc.get_entity_mut(h).ok_or("lost cut target")? = original;
        let delta = new - old;
        let receipt = relink::move_support(doc, batch, driver, [delta.x, delta.y], &[])?;
        if !batch.reconnected.contains(&h)
            || !batch.reconnected.is_disjoint(&self.cutters)
            || line(doc.get_entity(h).ok_or("lost reconnected LINE")?)? != after
        {
            return Err("reconnect must match the cut exactly and leave all cutters fixed".into());
        }
        result["reconnect"] = receipt;
        Ok(())
    }
}

pub(super) fn target<'a>(
    doc: &'a CadDocument,
    batch: &Batch,
    h: Handle,
) -> Result<&'a EntityType, String> {
    if batch.endpoint_edit == Some(h) {
        doc.get_entity(h)
            .ok_or_else(|| "missing validated support".into())
    } else {
        super::target(doc, h)
    }
}
