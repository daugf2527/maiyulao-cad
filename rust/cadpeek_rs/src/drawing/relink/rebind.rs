//! Delete a support only when its nominated, independent replacement has
//! exactly the same directed endpoints. Never search for a nearby segment.
use super::{endpoints, handle, hatch_loop, hex, source, Batch, Links};
use acadrust::{
    objects::{AssociativeData, DimensionOsnap, ObjectType},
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
    #[serde(default)]
    continuation_handles: Vec<String>,
}

fn check_chain(doc: &CadDocument, old: Handle, chain: &[Handle]) -> Result<(), String> {
    let (original, whole) = source(doc, old)?;
    let mut start = whole.p0;
    let mut unique = HashSet::new();
    for (i, &h) in chain.iter().enumerate() {
        if old == h || !unique.insert(h) {
            return Err("expected distinct replacement LINEs".into());
        }
        let (mut entity, span) = source(doc, h)?;
        if !doc
            .get_entity(h)
            .ok_or("missing LINE")?
            .common()
            .reactors
            .is_empty()
        {
            return Err("replacement LINE already has reactors".into());
        }
        entity.common_mut().handle = old;
        if original.common() != entity.common() {
            return Err("rebind requires matching LINE ownership, layer and properties".into());
        }
        if span.p0 != start {
            return Err("replacement LINEs must be ordered end to start".into());
        }
        if i + 1 != chain.len() {
            super::interior(kurbo::Line::new(start, whole.p1), span.p1)?;
            super::interior(whole, span.p1)?;
        }
        start = span.p1;
    }
    if start != whole.p1 {
        return Err("expected replacement with the same directed endpoints".into());
    }
    // A damaged drawing may omit a reactor while retaining the incoming link.
    crate::writeback::references::visit_typed(
        doc,
        &HashSet::new(),
        &unique,
        |owner, target, kind| {
            if unique.contains(&target) && kind != "draw order" {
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
    outer: [Handle; 2],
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
            *target = if reference.osnap_type == DimensionOsnap::End.osnap_type() {
                outer[1]
            } else {
                outer[0]
            };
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
    let mut chain = vec![new];
    for key in &spec.continuation_handles {
        chain.push(handle(key)?);
    }
    check_chain(doc, old, &chain)?;
    let last = *chain.last().ok_or("missing replacement")?;
    let mut links = Links::collect(doc, &[old])?;
    for &id in &links.dimensions {
        endpoints::validate(doc, id)?;
    }
    if chain.len() > 1 && links.hatches.is_empty() {
        return Err("replacement chain requires a HATCH boundary".into());
    }
    crate::drawing::path::check_pairs(chain.len(), links.hatches.len() + links.dimensions.len())?;
    for &id in &links.hatches {
        hatch_loop::verify_line_paths(doc, id, old).map_err(|e| e.to_string())?;
        let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
            return Err("missing HATCH".into());
        };
        let mut paths = fill.paths.clone();
        for path in &mut paths {
            if path.boundary_handles.contains(&old) {
                hatch_loop::replace_support(doc, path, old, &chain).map_err(|e| e.to_string())?;
            }
        }
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
            return Err("missing HATCH".into());
        };
        fill.paths = paths;
        fill.common.raw_record = None;
        batch.modified.insert(id);
        batch.retired_links.insert((id, old), "HATCH boundary");
    }
    for &id in &links.dimensions {
        transfer_dimension(doc, id, old, [new, last])?;
        batch.retired_links.insert((id, old), "DIMASSOC");
    }
    let original = doc.remove_entity(old).ok_or("lost original LINE")?;
    for &h in &chain {
        let reactors = original
            .common()
            .reactors
            .iter()
            .copied()
            .filter(|&id| links.hatches.contains(&id) || super::dim_links::references(doc, id, h))
            .collect();
        let replacement = doc
            .get_entity_mut(h)
            .ok_or("lost replacement LINE")?
            .common_mut();
        replacement.reactors = reactors;
        replacement.raw_record = None;
        batch.modified.insert(h);
    }
    for &id in &links.dimensions {
        endpoints::validate(doc, id)?;
    }
    for &id in &links.hatches {
        hatch_loop::verify_line_paths(doc, id, new).map_err(|e| e.to_string())?;
    }
    batch.deleted.insert(old);
    batch.modified.insert(old);
    links.lines = chain;
    let mut receipt = json!({
        "op":"delete","etype":"LINE","on_association":"rebind","handle_hex":hex(old),
        "replacement_handle_hex":hex(new),"removed_handles":[hex(old)],
        "associations":original.common().reactors.iter().copied().map(hex).collect::<Vec<_>>()
    });
    if links.lines.len() > 1 {
        receipt["continuation_handles"] = json!(links
            .lines
            .iter()
            .skip(1)
            .copied()
            .map(hex)
            .collect::<Vec<_>>());
    }
    links.replacement = Some(old);
    batch.relink = Some(links);
    batch.associations_updated = true;
    batch.record_lineage(super::Op::Delete, &[old], &[]);
    Ok((receipt, vec![], 0))
}

impl Links {
    pub(in crate::drawing) fn subdivided_hatches(&self) -> std::collections::BTreeSet<Handle> {
        if self.replacement.is_some() && self.lines.len() > 1 {
            self.hatches.clone()
        } else {
            Default::default()
        }
    }

    /// Prove that the only changes on surviving Model entities were the
    /// transferred reactors and the exact old-to-new HATCH substitutions.
    pub(in crate::drawing) fn reference_changes(
        &self,
        original: &CadDocument,
        read: &CadDocument,
    ) -> Result<std::collections::BTreeSet<Handle>, crate::CadError> {
        if self.merged.is_some() {
            return Ok(self.lines.iter().copied().collect());
        }
        let Some(old) = self.replacement else {
            return Ok(Default::default());
        };
        let bad = || crate::CadError::closed_world_unverified("unexpected rebind readback");
        let previous = original.get_entity(old).ok_or_else(bad)?;
        if previous.common().reactors.is_empty() || read.get_entity(old).is_some() {
            return Err(bad());
        }
        let first = *self.lines.first().ok_or_else(bad)?;
        let last = *self.lines.last().ok_or_else(bad)?;
        for &h in &self.lines {
            let mut expected = original.get_entity(h).ok_or_else(bad)?.clone();
            if !expected.common().reactors.is_empty() {
                return Err(bad());
            }
            for &id in &previous.common().reactors {
                if self.hatches.contains(&id)
                    || super::dim_links::data(original, id).is_some_and(|d| {
                        d.references.iter().flatten().any(|r| {
                            r.xrefs.as_slice() == [old]
                                && h == if r.osnap_type == DimensionOsnap::Start.osnap_type() {
                                    first
                                } else {
                                    last
                                }
                        })
                    })
                {
                    expected.common_mut().reactors.push(id);
                }
            }
            if read.get_entity(h) != Some(&expected) {
                return Err(bad());
            }
        }
        for &h in &self.hatches {
            let mut expected = original.get_entity(h).ok_or_else(bad)?.clone();
            let EntityType::Hatch(fill) = &mut expected else {
                return Err(bad());
            };
            let mut count = 0;
            for path in &mut fill.paths {
                if path.boundary_handles.contains(&old) {
                    hatch_loop::replace_support(original, path, old, &self.lines)
                        .map_err(|_| bad())?;
                    count += 1;
                }
            }
            let before = hatch_loop::verify_line_paths(original, h, old).map_err(|_| bad())?;
            let after = hatch_loop::verify_line_paths(read, h, first).map_err(|_| bad())?;
            if count != 1
                || read.get_entity(h) != Some(&expected)
                || !geo::Relate::relate(&before, &after).is_equal_topo()
            {
                return Err(bad());
            }
        }
        let mut changed = self.hatches.clone();
        changed.extend(&self.lines);
        Ok(changed)
    }
}
