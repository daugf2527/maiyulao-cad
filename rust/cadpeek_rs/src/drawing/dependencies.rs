//! One-hop edit evidence for a source handle, never inferred from proximity.
use super::{
    batch::{handle, hex},
    layout_space,
};
use crate::writeback::references;
use acadrust::{objects::ObjectType, CadDocument, Handle};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) fn reactor_kind(doc: &CadDocument, id: Handle) -> &str {
    match doc.objects.get(&id) {
        Some(ObjectType::Associative(a)) => &a.dxf_name,
        Some(ObjectType::Group(_)) => "GROUP",
        Some(_) => "object",
        None => doc
            .get_entity(id)
            .map_or("unresolved", |e| e.as_entity().entity_type()),
    }
}

pub fn dependencies(file: &str, key: &str, layout: &str, filters: bool) -> Result<Value, String> {
    if filters {
        return Err("InvalidArgs: dependencies takes no query filters".into());
    }
    let h = handle(key).map_err(|e| format!("InvalidArgs: {e}"))?;
    let (cached, _, version) = crate::doc_loader::load_versioned_doc(file, None)?;
    let doc = &cached.doc;
    let e = doc
        .get_entity(h)
        .ok_or("InvalidArgs: unknown entity handle")?;
    let c = e.common();
    let scope = reference_scope(doc, e, key, layout)?;
    let mut links = BTreeSet::new();
    references::visit_typed(doc, &Default::default(), &[h].into(), |from, to, kind| {
        if (from == h || to == h) && !to.is_null() {
            links.insert((from, to, kind.to_owned()));
            if links.len() > 4096 {
                return Err("InvalidArgs: dependency report exceeds 4096 links".into());
            }
        }
        Ok(())
    })?;
    let mut incoming = Vec::new();
    let mut outgoing = Vec::new();
    let mut blocker = super::transforms::validate_transform(doc, e).err();
    let needs_hatch_index = matches!(e, acadrust::EntityType::Hatch(_))
        || links.iter().any(|(from, to, kind)| {
            kind == "HATCH boundary"
                || (kind == "reactor"
                    && (*from == h || *to == h)
                    && matches!(
                        doc.get_entity(if *from == h { *to } else { *from }),
                        Some(acadrust::EntityType::Hatch(_))
                    ))
        });
    let hatch_index = if needs_hatch_index {
        Some(super::associative::AssociativeHatchIndex::build(doc)?)
    } else {
        None
    };
    if let (acadrust::EntityType::Hatch(hatch), Some(idx)) = (e, hatch_index.as_ref()) {
        if hatch.is_associative || hatch.paths.iter().any(|p| !p.boundary_handles.is_empty()) {
            if let Some(boundaries) = idx.verified_boundaries(doc, h) {
                blocker.get_or_insert_with(|| {
                    format!(
                        "associative HATCH {:X} follows boundary handles [{}]",
                        h.value(),
                        super::associative::format_handles(&boundaries)
                    )
                });
            } else {
                blocker.get_or_insert_with(|| "unsupported XY entity or incorrect etype".into());
            }
        }
    }
    for (from, to, kind) in links {
        let other = if from == h { to } else { from };
        let mut row = json!({"handle_hex":hex(other),"kind":kind});
        if kind == "reactor" {
            row["target_type"] = json!(reactor_kind(doc, other));
        }
        if let Some(ObjectType::Associative(a)) = doc.objects.get(&other) {
            describe_dimension(doc, h, other, &mut row);
            row["owner_hex"] = json!(hex(a.owner));
            row["owner_type"] = json!(reactor_kind(doc, a.owner));
            if let Some(d) = references::dependency(a) {
                row["read"] = json!(d.is_read_dependency);
                row["write"] = json!(d.is_write_dependency);
                row["dependent_on"] = json!(hex(d.dependent_on));
            }
        }
        if kind == "parameter" {
            super::parameters::describe_link(doc, from, to, &mut row);
        }
        if to == h && kind == "HATCH boundary" {
            if let Some(boundaries) = hatch_index
                .as_ref()
                .and_then(|idx| idx.verified_boundaries(doc, from))
            {
                row["associative"] = json!(true);
                row["boundary_handles"] =
                    json!(boundaries.iter().copied().map(hex).collect::<Vec<_>>());
                if boundaries.len() == 4 && matches!(e, acadrust::EntityType::Line(_)) {
                    row["move"] = json!("requires_batch_validation");
                }
                if boundaries.len() > 1 {
                    blocker.get_or_insert_with(|| {
                        format!(
                            "co-transform all HATCH {:X} boundary handles [{}]",
                            from.value(),
                            super::associative::format_handles(&boundaries)
                        )
                    });
                }
            } else {
                blocker.get_or_insert_with(|| format!("incoming {kind} from {}", hex(from)));
            }
        } else if from == h
            && kind == "reactor"
            && matches!(doc.get_entity(to), Some(acadrust::EntityType::Hatch(_)))
        {
            let reciprocal = hatch_index
                .as_ref()
                .and_then(|idx| idx.verified_boundaries(doc, to))
                .is_some_and(|b| b.contains(&h));
            if !reciprocal {
                blocker.get_or_insert_with(|| {
                    format!(
                        "protected reactor {:X} (HATCH) on {:X}; query --dependencies {:X}",
                        to.value(),
                        h.value(),
                        h.value()
                    )
                });
            }
        } else if to == h
            && (kind == "parameter" || references::blocks_modification(doc, from, &kind))
        {
            blocker.get_or_insert_with(|| format!("incoming {kind} from {}", hex(from)));
        }
        if from == h {
            outgoing.push(row);
        } else {
            incoming.push(row);
        }
    }
    let probe = &cached.probe;
    let incomplete = probe.skipped_records
        + probe.invalid_entities
        + probe.unknown_entities
        + probe.recovered_errors
        != 0
        || doc
            .block_records
            .iter()
            .any(crate::fidelity_ext::is_xref_block);
    Ok(json!({"ok":true,"scope":scope,
        "snapshot_version":version.token(),"handle_hex":hex(h),"etype":e.as_entity().entity_type(),
        "layer":c.layer,"locked":doc.layers.get(&c.layer).map(|l|l.is_locked()),
        "incoming":incoming,"outgoing":outgoing,"source_incomplete":incomplete,
        "transform_blocker":blocker}))
}

fn describe_dimension(doc: &CadDocument, h: Handle, other: Handle, row: &mut Value) {
    if let Some(d) = super::dim_links::data(doc, other) {
        row["dimension_handle"] = json!(hex(d.dimension));
        row["point_refs"] = json!(d
            .references
            .iter()
            .enumerate()
            .flat_map(|(slot, refs)| {
                refs.iter().map(move |r| json!({
                "slot": slot, "osnap": r.osnap_type,
                "main": r.xrefs.iter().copied().map(hex).collect::<Vec<_>>(),
                "intersection": r.intersection_objects.iter().copied().map(hex).collect::<Vec<_>>()
            }))
            })
            .collect::<Vec<_>>());
        if super::dim_links::references(doc, other, h)
            && matches!(doc.get_entity(h), Some(acadrust::EntityType::Line(_)))
        {
            row["move"] = json!("requires_batch_validation");
        }
    }
}

fn reference_scope(
    doc: &CadDocument,
    e: &acadrust::EntityType,
    key: &str,
    layout: &str,
) -> Result<&'static str, String> {
    let space = layout_space::of(doc, e)
        .ok_or("InvalidArgs: dependencies requires a top-level entity of Model or a sheet")?;
    let found = layout_space::name(doc, space);
    if !layout.eq_ignore_ascii_case("auto") && layout.to_lowercase() != found.to_lowercase() {
        return Err(format!("InvalidArgs: {key} is on layout {found}, not {layout}"));
    }
    Ok(if layout_space::model(doc) == Some(space) {
        "direct_decoded_model_references"
    } else {
        "direct_decoded_layout_references"
    })
}
