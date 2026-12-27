//! One-level `explode` operation (#496) for `INSERT` and `LWPOLYLINE`.
//! Reuses `acadrust::CadDocument::explode_entity`, pre-validates block flags,
//! reactors/dependencies, and entity budgets, registers any anonymous `*E`
//! fallback blocks in `batch.added_blocks`, and reports lost attribute values.

use super::{
    batch::{handle, hex, Batch},
    lineage::Op,
};
use crate::CadError;
use acadrust::{CadDocument, EntityType, Handle, Vector3};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[allow(dead_code)]
    op: String,
    handle_hex: String,
}

fn check_common_explodable(doc: &CadDocument, ent: &EntityType, batch: &Batch) -> Result<Handle, CadError> {
    let c = ent.common();
    if doc.layers.get(&c.layer).is_none_or(|l| l.is_locked()) {
        return Err(CadError::invalid_args(format!("locked or missing layer {}", c.layer)));
    }
    if !c.reactors.is_empty() {
        return Err(CadError::invalid_args("cannot explode object with reactors/dependencies"));
    }
    if c.xdictionary_handle.is_some() {
        return Err(CadError::invalid_args("cannot explode object with extension dictionary"));
    }
    let expected_owner = batch
        .space()
        .or_else(|| doc.block_records.get("*Model_Space").map(|b| b.handle))
        .ok_or_else(|| CadError::invalid_args("missing target space"))?;
    if !c.owner_handle.is_null() && c.owner_handle != expected_owner {
        return Err(CadError::invalid_args("object does not belong to target space"));
    }
    Ok(expected_owner)
}

fn validate_insert(doc: &CadDocument, ent: &EntityType) -> Result<(usize, Vec<Value>), CadError> {
    let Some(ins) = cad_kernel::as_insert(ent) else {
        return Err(CadError::invalid_args("expected INSERT"));
    };
    if ins.is_minsert() {
        return Err(CadError::invalid_args("cannot explode MINSERT"));
    }
    if ins.normal != Vector3::UNIT_Z {
        return Err(CadError::invalid_args("cannot explode non-XY INSERT"));
    }
    let br = doc
        .block_records
        .get(&ins.block_name)
        .ok_or_else(|| CadError::invalid_args(format!("unknown block '{}'", ins.block_name)))?;
    if !br.explodable {
        return Err(CadError::invalid_args(format!("block '{}' does not allow exploding", br.name)));
    }
    if br.flags.is_xref || br.flags.is_xref_overlay || br.flags.is_external || br.name.contains('|') {
        return Err(CadError::invalid_args(format!("cannot explode xref or external block '{}'", br.name)));
    }
    let lost_attrs: Vec<Value> = ins
        .attributes
        .iter()
        .map(|a| json!({ "tag": a.tag, "value": a.value }))
        .collect();
    let est = br.entity_handles.len();
    Ok((est, lost_attrs))
}

fn validate_target(doc: &CadDocument, ent: &EntityType) -> Result<(usize, Vec<Value>), CadError> {
    match ent {
        EntityType::LwPolyline(lp) => {
            if lp.normal != Vector3::UNIT_Z || lp.elevation != 0.0 || lp.vertices.len() < 2 {
                return Err(CadError::invalid_args(
                    "explode LWPOLYLINE requires planar XY polyline with >=2 vertices",
                ));
            }
            let segs = lp.vertices.len() - usize::from(!lp.is_closed);
            Ok((segs, Vec::new()))
        }
        other if cad_kernel::as_insert(other).is_some() => validate_insert(doc, other),
        other => Err(CadError::invalid_args(format!(
            "explode currently supports INSERT and LWPOLYLINE, got {}",
            other.as_entity().entity_type()
        ))),
    }
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Vec<Handle>, usize), CadError> {
    let req: Request = serde_json::from_value(raw).map_err(|e| CadError::invalid_args(e.to_string()))?;
    let h = handle(&req.handle_hex).map_err(CadError::invalid_args)?;
    let ent = doc
        .get_entity(h)
        .ok_or_else(|| CadError::invalid_args("unknown entity for explode"))?
        .clone();
    let target_owner = check_common_explodable(doc, &ent, batch)?;
    let (est_parts, lost_attrs) = validate_target(doc, &ent)?;
    batch.reserve(est_parts, est_parts).map_err(CadError::invalid_args)?;

    let before_blocks: HashSet<String> = doc
        .block_records
        .iter()
        .map(|b| b.name.to_lowercase())
        .collect();
    let parts = doc.explode_entity(&ent);
    if parts.is_empty() {
        return Err(CadError::invalid_args(
            "object cannot be exploded (no resulting parts)",
        ));
    }
    let extra = parts.len().saturating_sub(est_parts);
    if extra > 0 {
        batch.reserve(extra, extra).map_err(CadError::invalid_args)?;
    }

    let mut new_handles = Vec::with_capacity(parts.len());
    for mut part in parts {
        if crate::text_decode::entity_has_invalid_coords(&part) {
            return Err(CadError::invalid_args("exploded coordinates exceed safe bounds"));
        }
        let c = part.common_mut();
        c.handle = Handle::NULL;
        c.raw_record = None;
        c.owner_handle = target_owner;
        let nh = doc
            .add_entity(part)
            .map_err(|e| CadError::invalid_args(e.to_string()))?;
        new_handles.push(nh);
    }
    for b in doc.block_records.iter() {
        let key = b.name.to_lowercase();
        if !before_blocks.contains(&key) {
            batch.added_blocks.insert(key);
        }
    }
    doc.remove_entity(h)
        .ok_or_else(|| CadError::invalid_args("missing explode source"))?;
    batch.deleted.insert(h);
    batch.modified.insert(h);
    batch.record_lineage(Op::Explode, &[h], &new_handles);

    let result_hexes: Vec<String> = new_handles.iter().map(|&nh| hex(nh)).collect();
    let mut receipt = json!({
        "op": "explode",
        "handle_hex": hex(h),
        "removed_handles": [hex(h)],
        "result_handles": result_hexes,
        "attributes_lost": !lost_attrs.is_empty(),
    });
    if !lost_attrs.is_empty() {
        receipt["lost_attributes"] = Value::Array(lost_attrs);
    }
    Ok((receipt, new_handles, 0))
}
