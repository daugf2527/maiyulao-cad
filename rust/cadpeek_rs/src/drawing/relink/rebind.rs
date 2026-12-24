//! Delete a support only when its nominated, independent replacement has
//! exactly the same directed endpoints. Never search for a nearby segment.
use super::{endpoints, handle, hatch_loop, hex, source, Batch, Links};
use acadrust::{
    objects::{AssociativeData, ObjectType},
    CadDocument, EntityType, Handle,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    op: String,
    etype: String,
    on_association: String,
    handle_hex: String,
    replacement_handle_hex: String,
}

fn independent(doc: &CadDocument, h: Handle) -> Result<(), String> {
    let line = doc.get_entity(h).ok_or("missing replacement LINE")?;
    if !line.common().reactors.is_empty() {
        return Err("replacement LINE already has reactors".into());
    }
    // A damaged drawing may omit a reactor while retaining the incoming link.
    crate::writeback::references::visit_typed(
        doc,
        &HashSet::new(),
        &HashSet::from([h]),
        |owner, target, kind| {
            if target == h && kind != "draw order" {
                return Err(crate::CadError::invalid_args(format!(
                    "replacement LINE already referenced by {owner} ({kind})"
                )));
            }
            Ok(())
        },
    )
    .map_err(String::from)
}

fn transfer_dimension(
    doc: &mut CadDocument,
    id: Handle,
    old: Handle,
    new: Handle,
) -> Result<(), String> {
    let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
        return Err("missing DIMASSOC".into());
    };
    let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
        return Err("invalid DIMASSOC".into());
    };
    let mut changed = false;
    for reference in data.references.iter_mut().flatten() {
        let [target] = reference.xrefs.as_mut_slice() else {
            return Err("expected direct DIMASSOC endpoint".into());
        };
        if *target == old {
            *target = new;
            changed = true;
        }
    }
    if !changed {
        return Err("unmatched DIMASSOC reactor".into());
    }
    Ok(())
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Vec<Handle>, usize), String> {
    let spec: Replacement = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if spec.op != "delete" || spec.etype != "LINE" || spec.on_association != "rebind" {
        return Err("rebind requires explicit LINE deletion".into());
    }
    let old = handle(&spec.handle_hex)?;
    let new = handle(&spec.replacement_handle_hex)?;
    let (original_line, original_span) = source(doc, old)?;
    let (mut replacement_line, replacement_span) = source(doc, new)?;
    if old == new || original_span != replacement_span {
        return Err("expected a distinct LINE with the same directed endpoints".into());
    }
    // Compare validated copies only. The actual replacement keeps its identity.
    replacement_line.common_mut().handle = old;
    if original_line.common() != replacement_line.common() {
        return Err("rebind requires matching LINE ownership, layer and properties".into());
    }
    independent(doc, new)?;
    let mut links = Links::collect(doc, &[old])?;
    for &id in &links.dimensions {
        endpoints::validate(doc, id)?;
    }
    for &id in &links.hatches {
        hatch_loop::verify_line_paths(doc, id, old).map_err(|e| e.to_string())?;
    }
    for &id in &links.hatches {
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
            return Err("missing HATCH".into());
        };
        // Replace in place: order of source handles need not match edge order.
        for path in &mut fill.paths {
            for h in &mut path.boundary_handles {
                if *h == old {
                    *h = new;
                }
            }
        }
        fill.common.raw_record = None;
        batch.modified.insert(id);
        batch.retired_links.insert((id, old), "HATCH boundary");
    }
    for &id in &links.dimensions {
        transfer_dimension(doc, id, old, new)?;
        batch.retired_links.insert((id, old), "DIMASSOC");
    }
    let original = doc.remove_entity(old).ok_or("lost original LINE")?;
    let replacement = doc
        .get_entity_mut(new)
        .ok_or("lost replacement LINE")?
        .common_mut();
    replacement.reactors.clone_from(&original.common().reactors);
    replacement.raw_record = None;
    for &id in &links.dimensions {
        endpoints::validate(doc, id)?;
    }
    for &id in &links.hatches {
        hatch_loop::verify_line_paths(doc, id, new).map_err(|e| e.to_string())?;
    }
    batch.deleted.insert(old);
    batch.modified.extend([old, new]);
    links.lines.push(new);
    let receipt = json!({
        "op":"delete","etype":"LINE","on_association":"rebind","handle_hex":hex(old),
        "replacement_handle_hex":hex(new),"removed_handles":[hex(old)],
        "associations":original.common().reactors.iter().copied().map(hex).collect::<Vec<_>>()
    });
    links.replacement = Some((old, new));
    batch.relink = Some(links);
    batch.associations_updated = true;
    Ok((receipt, vec![], 0))
}

impl Links {
    /// Prove that the only changes on surviving Model entities were the
    /// transferred reactors and the exact old-to-new HATCH substitutions.
    pub(in crate::drawing) fn reference_changes(
        &self,
        original: &CadDocument,
        read: &CadDocument,
    ) -> Result<std::collections::BTreeSet<Handle>, crate::CadError> {
        let Some((old, new)) = self.replacement else {
            return Ok(Default::default());
        };
        let bad = || crate::CadError::closed_world_unverified("unexpected rebind readback");
        let previous = original.get_entity(old).ok_or_else(bad)?;
        let mut replacement = original.get_entity(new).ok_or_else(bad)?.clone();
        if previous.common().reactors.is_empty()
            || !replacement.common().reactors.is_empty()
            || read.get_entity(old).is_some()
        {
            return Err(bad());
        }
        replacement
            .common_mut()
            .reactors
            .clone_from(&previous.common().reactors);
        if read.get_entity(new) != Some(&replacement) {
            return Err(bad());
        }
        for &h in &self.hatches {
            let mut expected = original.get_entity(h).ok_or_else(bad)?.clone();
            let EntityType::Hatch(fill) = &mut expected else {
                return Err(bad());
            };
            let mut count = 0;
            for path in &mut fill.paths {
                for target in &mut path.boundary_handles {
                    if *target == old {
                        *target = new;
                        count += 1;
                    }
                }
            }
            if count != 1 || read.get_entity(h) != Some(&expected) {
                return Err(bad());
            }
        }
        let mut changed = self.hatches.clone();
        changed.insert(new);
        Ok(changed)
    }
}
