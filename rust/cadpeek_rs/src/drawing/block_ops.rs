//! Block table rename and in-place selection blockification operations for `EditTransaction`.
//! Enables AI agents to assign semantic block names to recovered `PDF_BLK_{n}` definitions
//! and wrap isolated 1-off symbol handles into reusable `BlockRecord` + `Insert` pairs.

use super::{
    batch::{hex, Batch},
    entities::{block_record, valid_name},
    layout_space,
    lineage::Op,
    schema::Point,
};
use crate::{
    expander::{as_insert_mut, insert_entity},
    fidelity_ext::is_xref_block,
    CadError,
};
use acadrust::{
    entities::Insert, types::Transform, CadDocument, EntityType, Handle, Vector3,
};
use cad_scene_ir::decode_ctx::DocDecodeCtx;
use cad_scene_ir::geometry_core::{leaf_entity_bbox_mat4, TextSource};
use cad_scene_ir::transform::Mat4;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

const MAX_BLOCKIFY_HANDLES: usize = 512;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameBlockOp {
    #[allow(dead_code)]
    op: String,
    old_name: String,
    new_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockifyOp {
    #[allow(dead_code)]
    op: String,
    name: String,
    handles: Vec<String>,
    #[serde(default)]
    base_point: Option<Point>,
    #[serde(default)]
    layer: Option<String>,
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Vec<Handle>, usize), CadError> {
    let op_name = raw.get("op").and_then(Value::as_str).unwrap_or("");
    match op_name {
        "rename_block" => apply_rename_block(doc, batch, raw),
        "blockify" => apply_blockify(doc, batch, raw),
        other => Err(CadError::invalid_args(format!(
            "unsupported block operation '{other}'"
        ))),
    }
}

fn apply_rename_block(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Vec<Handle>, usize), CadError> {
    let req: RenameBlockOp =
        serde_json::from_value(raw).map_err(|e| CadError::invalid_args(e.to_string()))?;
    if req.old_name.trim().is_empty() || !valid_name(&req.new_name) {
        return Err(CadError::invalid_args(format!(
            "rename_block requires non-empty old_name and valid new_name (got '{}' -> '{}')",
            req.old_name, req.new_name
        )));
    }
    let old_br = doc
        .block_records
        .get(&req.old_name)
        .ok_or_else(|| CadError::invalid_args(format!("unknown block '{}'", req.old_name)))?;
    if old_br.is_model_space()
        || old_br.is_paper_space()
        || old_br.is_anonymous()
        || is_xref_block(old_br)
        || super::is_dynamic_block_record(doc, old_br.handle)
    {
        return Err(CadError::invalid_args(format!(
            "rename_block refuses system, anonymous, xref, or dynamic block '{}'",
            old_br.name
        )));
    }
    if !req.old_name.eq_ignore_ascii_case(&req.new_name) && doc.block_records.contains(&req.new_name)
    {
        return Err(CadError::invalid_args(format!(
            "block '{}' already exists",
            req.new_name
        )));
    }
    let prev_name = old_br.name.clone();
    let prev_key = prev_name.to_lowercase();
    let new_key = req.new_name.to_lowercase();
    doc.block_records
        .rename(&prev_name, req.new_name.clone())
        .map_err(|e| CadError::invalid_args(e.to_string()))?;

    let ins_handles: Vec<Handle> = doc
        .entities()
        .filter_map(|e| {
            let ins = cad_kernel::as_insert(e)?;
            ins.block_name
                .eq_ignore_ascii_case(&prev_name)
                .then_some(e.common().handle)
        })
        .collect();
    for &ins_h in &ins_handles {
        if let Some(ent) = doc.get_entity_mut(ins_h) {
            if let Some(ins) = as_insert_mut(ent) {
                ins.block_name = req.new_name.clone();
            }
        }
        batch.modified.insert(ins_h);
        batch.bump_touch(ins_h);
    }

    if let Some(cost) = batch.costs.remove(&prev_key) {
        batch.costs.insert(new_key.clone(), cost);
    }
    if let Some(depth) = batch.subtree_depths.remove(&prev_key) {
        batch.subtree_depths.insert(new_key.clone(), depth);
    }
    if batch.added_blocks.remove(&prev_key) {
        batch.added_blocks.insert(new_key);
    } else if let Some((_, mapped)) = batch
        .renamed_blocks
        .iter_mut()
        .find(|(_, v)| v.eq_ignore_ascii_case(&prev_name))
    {
        *mapped = req.new_name.clone();
    } else {
        batch.renamed_blocks.insert(prev_key, req.new_name.clone());
    }

    Ok((
        json!({
            "op": "rename_block",
            "old_name": prev_name,
            "new_name": req.new_name,
            "inserts_updated": ins_handles.len(),
        }),
        Vec::new(),
        0,
    ))
}

fn validate_blockify_targets(
    doc: &CadDocument,
    batch: &Batch,
    raw_handles: &[String],
    space: Handle,
) -> Result<Vec<Handle>, CadError> {
    if raw_handles.is_empty() || raw_handles.len() > MAX_BLOCKIFY_HANDLES {
        return Err(CadError::invalid_args(format!(
            "blockify expects 1..={MAX_BLOCKIFY_HANDLES} handles (got {})",
            raw_handles.len()
        )));
    }
    let mut seen = HashSet::with_capacity(raw_handles.len());
    let mut resolved = Vec::with_capacity(raw_handles.len());
    // One index for every target: each unindexed dynamic-record test of a nested
    // INSERT walked every object of the drawing.
    let dynamic_blocks = cad_kernel::DynamicBlockIndex::default();
    for s in raw_handles {
        let h = batch.reference(s).map_err(CadError::invalid_args)?;
        if !seen.insert(h) {
            return Err(CadError::invalid_args(format!(
                "blockify received duplicate handle {}",
                hex(h)
            )));
        }
        if batch.deleted.contains(&h) {
            return Err(CadError::invalid_args(format!(
                "blockify target {} was already deleted",
                hex(h)
            )));
        }
        let ent = doc
            .get_entity(h)
            .ok_or_else(|| CadError::invalid_args(format!("missing entity {}", hex(h))))?;
        if layout_space::of(doc, ent) != Some(space) {
            return Err(CadError::invalid_args(format!(
                "blockify target {} must reside on the same layout sheet",
                hex(h)
            )));
        }
        ensure_blockifiable_entity(doc, ent, h, &dynamic_blocks)?;
        resolved.push(h);
    }
    Ok(resolved)
}

/// Refuses what blockify cannot wrap; a nested INSERT's record is tested for being
/// dynamic through `dynamic_blocks`, the one index of `doc` shared by every target.
pub(super) fn ensure_blockifiable_entity(
    doc: &CadDocument,
    ent: &EntityType,
    h: Handle,
    dynamic_blocks: &cad_kernel::DynamicBlockIndex,
) -> Result<(), CadError> {
    if matches!(ent, EntityType::Viewport(_) | EntityType::Dimension(_)) {
        return Err(CadError::invalid_args(format!(
            "blockify refuses viewport or dimension entity {}",
            hex(h)
        )));
    }
    if matches!(ent, EntityType::Hatch(ht) if ht.is_associative) {
        return Err(CadError::invalid_args(format!(
            "blockify refuses associative hatch {}",
            hex(h)
        )));
    }
    if !ent.common().reactors.is_empty() {
        return Err(CadError::invalid_args(format!(
            "blockify refuses entity {} with active reactors",
            hex(h)
        )));
    }
    if let Some(ins) = cad_kernel::as_insert(ent) {
        let br = cad_kernel::resolve_insert_block(doc, ins).ok_or_else(|| {
            CadError::invalid_args(format!("unknown nested block '{}'", ins.block_name))
        })?;
        if br.is_anonymous()
            || is_xref_block(br)
            || super::is_dynamic_block_record_in(doc, br.handle, Some(dynamic_blocks))
        {
            return Err(CadError::invalid_args(format!(
                "blockify refuses dynamic, anonymous, or xref insert '{}'",
                ins.block_name
            )));
        }
    }
    Ok(())
}

fn resolve_base_point(
    doc: &CadDocument,
    handles: &[Handle],
    explicit: Option<Point>,
) -> Result<Point, CadError> {
    if let Some(bp) = explicit {
        if !bp[0].is_finite() || !bp[1].is_finite() {
            return Err(CadError::invalid_args(
                "blockify base_point must be finite",
            ));
        }
        return Ok(bp);
    }
    let decode = DocDecodeCtx::from_doc(doc, None);
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &h in handles {
        let Some(ent) = doc.get_entity(h) else {
            continue;
        };
        if let Some(b) = leaf_entity_bbox_mat4(ent, &Mat4::IDENTITY, true, TextSource { doc, decode: &decode }) {
            if b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite() {
                min_x = min_x.min(b.0);
                min_y = min_y.min(b.1);
                max_x = max_x.max(b.2);
                max_y = max_y.max(b.3);
            }
        }
    }
    if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite() {
        Ok([0.5 * (min_x + max_x), 0.5 * (min_y + max_y)])
    } else {
        Ok([0.0, 0.0])
    }
}

fn translate_entity_local(ent: &mut EntityType, offset: Vector3) {
    let moved = Transform::from_translation(offset);
    if let Some(ins) = as_insert_mut(ent) {
        ins.insert_point = ins.insert_point + offset;
        ins.common.extended_data.apply_transform(&moved);
        for a in &mut ins.attributes {
            a.insertion_point = a.insertion_point + offset;
            if a.horizontal_alignment.to_value() != 0 || a.vertical_alignment.to_value() != 0 {
                a.alignment_point = a.alignment_point + offset;
            }
        }
    } else {
        ent.apply_transform(&moved);
    }
}

fn apply_blockify(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Vec<Handle>, usize), CadError> {
    let req: BlockifyOp =
        serde_json::from_value(raw).map_err(|e| CadError::invalid_args(e.to_string()))?;
    if !valid_name(&req.name) {
        return Err(CadError::invalid_args(format!(
            "invalid block name '{}'",
            req.name
        )));
    }
    if doc.block_records.contains(&req.name) {
        return Err(CadError::invalid_args(format!(
            "block '{}' already exists",
            req.name
        )));
    }
    let space = batch.space().ok_or_else(|| {
        CadError::invalid_args("blockify targets must reside on Model or a single layout sheet")
    })?;
    let resolved = validate_blockify_targets(doc, batch, &req.handles, space)?;
    let [ox, oy] = resolve_base_point(doc, &resolved, req.base_point)?;
    batch
        .reserve(1, resolved.len())
        .map_err(CadError::invalid_args)?;

    let insert_layer = match req.layer.as_deref() {
        Some(name) => doc
            .layers
            .get(name)
            .map(|l| l.name.clone())
            .ok_or_else(|| CadError::invalid_args(format!("unknown layer '{name}'")))?,
        None => doc
            .get_entity(resolved[0])
            .map(|e| e.common().layer.clone())
            .unwrap_or_else(|| "0".to_owned()),
    };

    let br_handle = block_record(doc, &req.name, false).map_err(CadError::invalid_args)?;
    let offset = Vector3::new(-ox, -oy, 0.0);
    for &h in &resolved {
        let mut local = doc
            .get_entity(h)
            .ok_or_else(|| CadError::invalid_args(format!("missing entity {}", hex(h))))?
            .clone();
        local.common_mut().handle = Handle::NULL;
        local.common_mut().owner_handle = br_handle;
        local.common_mut().reactors.clear();
        local.common_mut().xdictionary_handle = None;
        translate_entity_local(&mut local, offset);
        let member = doc.add_entity(local)
            .map_err(|e| CadError::invalid_args(e.to_string()))?;
        // Each definition member descends from one original. The new INSERT
        // replaces the full selection only after all members have been copied.
        batch.record_lineage(Op::Copy, &[h], &[member]);
        batch.deleted.insert(h);
        batch.modified.insert(h);
    }
    doc.remove_entities(resolved.iter().copied());

    let mut ins = Insert::new(req.name.clone(), Vector3::new(ox, oy, 0.0));
    ins.common.owner_handle = space;
    ins.common.layer = insert_layer;
    let ins_h = doc
        .add_entity(insert_entity(ins))
        .map_err(|e| CadError::invalid_args(e.to_string()))?;
    batch.record_lineage(Op::Blockify, &resolved, &[ins_h]);
    let key = req.name.to_lowercase();
    batch.added_blocks.insert(key.clone());
    batch.costs.insert(key, resolved.len());

    Ok((
        json!({
            "op": "blockify",
            "block": req.name,
            "handle_hex": hex(ins_h),
            "base_point": [ox, oy],
            "absorbed_count": resolved.len(),
        }),
        vec![ins_h],
        0,
    ))
}
