//! Extended transactional editing supporting:
//! - Optional new layers and blocks alongside `op: "add"` and geometric edits.
//! - Configurable operation/entity/geometry budgets (default 10k ops / 120k ents, opt-in 500k).
//! - Pre-write in-memory `protect` enforcement (zero post-write `remove_file` exposure window).
//! - Controlled `allow_lossy: true` editing on real-world dirty/TArch/XRef drawings with
//!   strict ordering: edit -> `std::ptr::eq` untouched-entity proof -> preflight sanitize ->
//!   two-tier readback (100% strict on edited/added handles, fidelity report on legacy records).
//! - Summary-only responses by default so large edits cannot blow up the 64 MiB JS heap.

use super::{
    associative,
    batch::{handle, Batch},
    closed_world, document,
    entities::{block_record, point, valid_name},
    evidence, layout_space, new_target, properties,
    schema::{Block, LayerSpec, Shape},
    session::{self, parse_drawing_limits},
};
use crate::{cache_version::check_cancelled, writeback, CadError};
use acadrust::{CadDocument, EntityType, Handle, Layer};
use cad_scene_ir::decode_ctx::DocDecodeCtx;
use cad_scene_ir::geometry_core::{leaf_entity_bbox_mat4, TextSource};
use cad_scene_ir::transform::Mat4;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

pub(crate) const DEFAULT_MAX_EDIT_OPS: usize = 10_000;
pub(crate) const HARD_MAX_EDIT_OPS: usize = 500_000;
const MAX_RETURN_ITEMS: usize = 10_000;
const MAX_SAMPLE_HANDLES: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditExtendedReq {
    snapshot_version: String,
    operations: Vec<Value>,
    #[serde(default)]
    layers: Vec<LayerSpec>,
    #[serde(default)]
    blocks: Vec<Block>,
    #[serde(default)]
    font_file: Option<String>,
    #[serde(default, alias = "big_font_file")]
    bigfont_file: Option<String>,
    #[serde(default)]
    text_styles: Vec<super::schema::TextStyleSpec>,
    #[serde(default)]
    dimension_styles: Vec<super::schema::Style>,
    #[serde(default)]
    linetypes: Vec<super::schema::LineTypeSpec>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    allow_lossy: Option<bool>,
    #[serde(default, alias = "strict_lossless")]
    strict: bool,
    #[serde(default)]
    max_operations: Option<usize>,
    #[serde(default)]
    max_entities: Option<usize>,
    #[serde(default)]
    max_geometry_budget: Option<usize>,
    #[serde(default)]
    include_entities: bool,
    #[serde(default)]
    include_changes: bool,
    #[serde(default)]
    include_impact: bool,
    #[serde(default)]
    assertions: Vec<evidence::Assertion>,
    #[serde(default)]
    expected_changes: Option<closed_world::ExpectedChanges>,
}

#[derive(Default)]
pub(crate) struct ProtectSpec {
    pub layers: Vec<String>,
    pub handles: Vec<String>,
}

#[cfg(test)]
pub(crate) fn edit_extended(
    file: &str,
    spec: &Value,
    out: &str,
    protect: &ProtectSpec,
) -> Result<Value, String> {
    edit_extended_with_cached(file, spec, out, protect, None).map_err(String::from)
}

fn validate_request(req: &EditExtendedReq) -> Result<(usize, usize, usize), CadError> {
    if req.assertions.len() > 1024 {
        return Err(CadError::invalid_args(
            "edit accepts at most 1024 assertions",
        ));
    }
    let op_cap = req.max_operations.unwrap_or(DEFAULT_MAX_EDIT_OPS);
    if op_cap == 0 || op_cap > HARD_MAX_EDIT_OPS {
        return Err(CadError::invalid_args(format!(
            "max_operations must be within 1..={HARD_MAX_EDIT_OPS} (got {op_cap})"
        )));
    }
    let has_style_or_symbol_updates = req.font_file.is_some()
        || req.bigfont_file.is_some()
        || !req.text_styles.is_empty()
        || !req.dimension_styles.is_empty()
        || !req.linetypes.is_empty()
        || !req.layers.is_empty()
        || !req.blocks.is_empty();
    if req.snapshot_version.trim().is_empty()
        || (req.operations.is_empty() && !has_style_or_symbol_updates)
        || req.operations.len() > op_cap
    {
        return Err(CadError::invalid_args(format!(
            "edit requires snapshot_version and 1..={op_cap} operations (got {})",
            req.operations.len()
        )));
    }
    let (ent_cap, geom_budget) = parse_drawing_limits(req.max_entities, req.max_geometry_budget)
        .map_err(CadError::invalid_args)?;
    Ok((op_cap, ent_cap, geom_budget))
}

fn add_new_layers(doc: &mut CadDocument, layers: Vec<LayerSpec>) -> Result<(), CadError> {
    for layer in layers {
        if !valid_name(&layer.name) || (layer.rgb.is_none() && layer.color == 0) {
            return Err(CadError::invalid_args(format!(
                "invalid layer '{}' (color must be 1..255 or rgb [r, g, b])",
                layer.name
            )));
        }
        if doc.layers.contains(&layer.name) {
            return Err(CadError::invalid_args(format!(
                "duplicate layer '{}' already exists in source drawing",
                layer.name
            )));
        }
        let color = properties::layer_color(layer.color, layer.rgb)?;
        let mut l = Layer::with_color(layer.name, color);
        if let Some(w) = layer.lineweight {
            l.line_weight = w.native().map_err(CadError::invalid_args)?;
        }
        // Defaults must use the spelling stored in the source table too.
        let name = layer.linetype.as_deref().unwrap_or(&l.line_type);
        l.line_type = properties::line_type(doc, name).map_err(CadError::invalid_args)?;
        if let Some(plot) = layer.plot {
            l.is_plottable = plot;
        }
        if let Some(tr) = layer.transparency {
            properties::apply_layer_transparency(doc, &mut l, tr)?;
        }
        l.handle = doc.allocate_handle();
        doc.layers
            .add(l)
            .map_err(|e| CadError::invalid_args(e.to_string()))?;
    }
    Ok(())
}

fn add_new_blocks(
    doc: &mut CadDocument,
    batch: &mut Batch,
    blocks: Vec<Block>,
    ent_cap: usize,
    geom_budget: usize,
) -> Result<HashSet<String>, CadError> {
    if blocks.len() > 1024 {
        return Err(CadError::invalid_args("maximum 1024 new blocks per edit"));
    }
    let mut added = HashSet::new();
    let mut total_block_entities = 0usize;
    let mut depths = HashMap::<String, usize>::new();
    for block in blocks {
        if !valid_name(&block.name)
            || doc.block_records.contains(&block.name)
            || block.entities.is_empty()
        {
            return Err(CadError::invalid_args(format!(
                "invalid, empty or duplicate block {}",
                block.name
            )));
        }
        total_block_entities = total_block_entities.saturating_add(block.entities.len());
        if total_block_entities > ent_cap {
            return Err(CadError::invalid_args(format!(
                "new block entities exceed max_entities ({ent_cap})"
            )));
        }
        let mut tags = HashSet::new();
        let mut depth = 1usize;
        let mut cost = 0usize;
        for item in &block.entities {
            if let Shape::Attdef { tag, .. } = &item.shape {
                if !tags.insert(tag.to_uppercase()) {
                    return Err(CadError::invalid_args(format!(
                        "duplicate attribute tag {tag}"
                    )));
                }
            }
            let units = if let Shape::Insert { block: child, .. } = &item.shape {
                let key = child.to_lowercase();
                let child_depth = depths.get(&key).ok_or_else(|| {
                    CadError::invalid_args(format!("expected earlier new block {child}"))
                })?;
                depth = depth.max(1 + child_depth);
                batch.costs[&key].saturating_add(1)
            } else {
                document::weight(item)
            };
            cost = cost.saturating_add(units);
            if cost > geom_budget
                || cad_kernel::check_block_expand(depth.saturating_sub(1), &block.name, &[])
                    != cad_kernel::BlockExpandGuard::Allow
            {
                return Err(CadError::invalid_args(
                    "nested block exceeds geometry budget or depth",
                ));
            }
        }
        let owner = block_record(doc, &block.name, false).map_err(CadError::invalid_args)?;
        if let Some(bp) = block.base_point {
            if !bp[0].is_finite() || !bp[1].is_finite() {
                return Err(CadError::invalid_args(format!(
                    "block {} base_point must be finite",
                    block.name
                )));
            }
            if let Some(br) = doc.block_records.get_mut(&block.name) {
                br.base_point = point(bp);
            }
        }
        if !tags.is_empty() {
            if let Some(br) = doc.block_records.get_mut(&block.name) {
                br.flags.has_attributes = true;
            }
        }
        for (i, item) in block.entities.into_iter().enumerate() {
            let dim = if matches!(item.shape, Shape::Dimension { .. }) {
                batch.dimension_index(doc).map_err(CadError::invalid_args)?
            } else {
                0
            };
            super::center_mark::add_items(doc, item, Some(owner), dim).map_err(|e| {
                CadError::invalid_args(format!("block {} entities[{i}]: {e}", block.name))
            })?;
        }
        let key = block.name.to_lowercase();
        depths.insert(key.clone(), depth);
        batch.costs.insert(key.clone(), cost);
        added.insert(key);
    }
    Ok(added)
}

fn parse_protect_handles(protect: &ProtectSpec) -> Result<HashSet<Handle>, CadError> {
    let mut out = HashSet::with_capacity(protect.handles.len());
    for raw in &protect.handles {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let hex_part = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .unwrap_or(trimmed);
        let h = handle(hex_part).map_err(|e| {
            CadError::invalid_args(format!("invalid protect handle '{trimmed}': {e}"))
        })?;
        out.insert(h);
    }
    Ok(out)
}

fn check_prewrite_protect(
    original: &CadDocument,
    working: &CadDocument,
    batch: &Batch,
    protect: &ProtectSpec,
) -> Result<(), CadError> {
    if protect.layers.is_empty() && protect.handles.is_empty() {
        return Ok(());
    }
    let prot_layers: HashSet<String> = protect
        .layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let prot_handles = parse_protect_handles(protect)?;
    for &h in batch.modified.iter().chain(&batch.deleted).chain(&batch.detach.objects).chain(&batch.reordered) {
        if prot_handles.contains(&h) {
            return Err(CadError::invalid_args(format!(
                "COACH_PROTECTED_GEOMETRY_MODIFIED: edit modifies protected handle {:X}",
                h.value()
            )));
        }
        if let Some(ent) = original.get_entity(h) {
            if prot_layers.contains(&ent.common().layer.to_ascii_lowercase()) {
                return Err(CadError::invalid_args(format!(
                    "COACH_PROTECTED_GEOMETRY_MODIFIED: edit touches handle {:X} on protected layer '{}'",
                    h.value(),
                    ent.common().layer
                )));
            }
        }
        if let Some(ent) = working.get_entity(h) {
            if prot_layers.contains(&ent.common().layer.to_ascii_lowercase()) {
                return Err(CadError::invalid_args(format!(
                    "COACH_PROTECTED_GEOMETRY_MODIFIED: edit moves/sets handle {:X} onto protected layer '{}'",
                    h.value(),
                    ent.common().layer
                )));
            }
        }
    }
    for h in batch.created_handles() {
        if let Some(ent) = working.get_entity(h) {
            if prot_layers.contains(&ent.common().layer.to_ascii_lowercase()) {
                return Err(CadError::invalid_args(format!(
                    "COACH_PROTECTED_GEOMETRY_MODIFIED: added entity {:X} lands on protected layer '{}'",
                    h.value(),
                    ent.common().layer
                )));
            }
        }
    }
    Ok(())
}

fn check_protected_entities_survive_preflight(
    original: &CadDocument,
    working: &CadDocument,
    protect: &ProtectSpec,
) -> Result<(), CadError> {
    if protect.layers.is_empty() && protect.handles.is_empty() {
        return Ok(());
    }
    let prot_layers: HashSet<String> = protect
        .layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let prot_handles = parse_protect_handles(protect)?;
    for ent in original.entities() {
        let h = ent.common().handle;
        let is_prot = prot_handles.contains(&h)
            || prot_layers.contains(&ent.common().layer.to_ascii_lowercase());
        if is_prot && working.get_entity(h).is_none() {
            return Err(CadError::invalid_args(format!(
                "COACH_PROTECTED_GEOMETRY_MODIFIED: preflight would strip protected entity {:X} on layer '{}'",
                h.value(),
                ent.common().layer
            )));
        }
    }
    Ok(())
}

fn verify_untouched_cow(
    original: &CadDocument,
    working: &CadDocument,
    batch: &Batch,
    added_blocks: &HashSet<String>,
) -> Result<(), CadError> {
    for entity in original.entities() {
        let h = entity.common().handle;
        if !batch.modified.contains(&h)
            && !working
                .get_entity(h)
                .is_some_and(|saved| std::ptr::eq(entity, saved))
        {
            return Err(CadError::lossy_write_refused(format!(
                "unintended edit at {h}"
            )));
        }
    }
    layout_space::verify_blocks(original, working, batch, added_blocks)
}

fn expand_extents_incremental(doc: &mut CadDocument, handles: &[Handle]) {
    let decode = DocDecodeCtx::from_doc(doc, None);
    let mut acc: Option<[f64; 4]> = None;
    for &h in handles {
        let Some(ent) = doc.get_entity(h) else {
            continue;
        };
        if let Some(b) = leaf_entity_bbox_mat4(ent, &Mat4::IDENTITY, true, TextSource { doc, decode: &decode }) {
            if b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite() {
                acc = Some(match acc {
                    Some(a) => [a[0].min(b.0), a[1].min(b.1), a[2].max(b.2), a[3].max(b.3)],
                    None => [b.0, b.1, b.2, b.3],
                });
            }
        }
    }
    if let Some([x0, y0, x1, y1]) = acc {
        let min = &mut doc.header.model_space_extents_min;
        min.x = min.x.min(x0);
        min.y = min.y.min(y0);
        let max = &mut doc.header.model_space_extents_max;
        max.x = max.x.max(x1);
        max.y = max.y.max(y1);
    }
}

fn normalize_common_for_version<'a>(
    read: &CadDocument,
    expected_entity: &EntityType,
    actual: &'a acadrust::entities::EntityCommon,
) -> std::borrow::Cow<'a, acadrust::entities::EntityCommon> {
    let normalized = writeback::normalize_table_roundtrip_common(read, expected_entity, actual);
    let expected = expected_entity.common();
    let version = read.version;
    if version <= acadrust::DxfVersion::AC1014
        && expected.line_weight == acadrust::types::LineWeight::ByLayer
        && normalized.line_weight == acadrust::types::LineWeight::Value(0)
    {
        let mut norm = normalized.into_owned();
        norm.line_weight = acadrust::types::LineWeight::ByLayer;
        return std::borrow::Cow::Owned(norm);
    }
    normalized
}

fn describe_entity_diff(
    working: &CadDocument,
    read: &CadDocument,
    expected: &EntityType,
    actual: &EntityType,
) -> Option<String> {
    let a = expected.common();
    let b_cow = normalize_common_for_version(read, expected, actual.common());
    let b = b_cow.as_ref();
    let same = if writeback::r12::native(working, read) {
        let owner = writeback::r12::Identities::new(working, read).block(a.owner_handle);
        writeback::same_owned(a, b, owner)
    } else {
        writeback::same_common(a, b)
    };
    if !same {
        let mut diffs = Vec::new();
        if a.handle != b.handle { diffs.push(format!("handle({:?}->{:?})", a.handle, b.handle)); }
        if a.owner_handle != b.owner_handle { diffs.push(format!("owner({:?}->{:?})", a.owner_handle, b.owner_handle)); }
        if a.layer != b.layer { diffs.push(format!("layer({}->{} )", a.layer, b.layer)); }
        if a.color != b.color { diffs.push(format!("color({:?}->{:?})", a.color, b.color)); }
        if a.color_name != b.color_name { diffs.push(format!("color_name({:?}->{:?})", a.color_name, b.color_name)); }
        if a.line_weight != b.line_weight { diffs.push(format!("line_weight({:?}->{:?})", a.line_weight, b.line_weight)); }
        if a.invisible != b.invisible { diffs.push(format!("invisible({}->{})", a.invisible, b.invisible)); }
        if a.transparency != b.transparency { diffs.push(format!("transparency({:?}->{:?})", a.transparency, b.transparency)); }
        if a.linetype != b.linetype { diffs.push(format!("linetype({}->{} )", a.linetype, b.linetype)); }
        if (a.linetype_scale - b.linetype_scale).abs() > 1e-9 { diffs.push(format!("linetype_scale({}->{})", a.linetype_scale, b.linetype_scale)); }
        if a.material_handle != b.material_handle { diffs.push(format!("material({:?}->{:?})", a.material_handle, b.material_handle)); }
        if a.xdictionary_handle != b.xdictionary_handle { diffs.push(format!("xdict({:?}->{:?})", a.xdictionary_handle, b.xdictionary_handle)); }
        if a.reactors != b.reactors { diffs.push(format!("reactors({:?}->{:?})", a.reactors, b.reactors)); }
        return Some(format!("common[{}]", if diffs.is_empty() { "other".to_owned() } else { diffs.join(",") }));
    }
    if !writeback::same_entity_geometry(working, read, expected, actual) {
        return Some(describe_geometry_diff(expected, actual));
    }
    None
}

fn describe_geometry_diff(expected: &EntityType, actual: &EntityType) -> String {
    match (expected, actual) {
        (EntityType::Text(x), EntityType::Text(y)) => {
            let mut d = Vec::new();
            if x.style != y.style {
                d.push(format!("style({}->{})", x.style, y.style));
            }
            if x.value != y.value {
                d.push("value".to_owned());
            }
            if x.horizontal_alignment != y.horizontal_alignment {
                d.push("h_align".to_owned());
            }
            if x.vertical_alignment != y.vertical_alignment {
                d.push("v_align".to_owned());
            }
            if x.alignment_point != y.alignment_point {
                d.push("alignment_point".to_owned());
            }
            if x.generation_flags != y.generation_flags {
                d.push("generation_flags".to_owned());
            }
            if (x.width_factor - y.width_factor).abs() > 1e-9 {
                d.push("width_factor".to_owned());
            }
            if (x.oblique_angle - y.oblique_angle).abs() > 1e-9 {
                d.push("oblique_angle".to_owned());
            }
            if !d.is_empty() {
                return format!("text[{}]", d.join(","));
            }
        }
        (EntityType::MText(x), EntityType::MText(y)) => {
            let mut d = Vec::new();
            if x.style != y.style {
                d.push(format!("style({}->{})", x.style, y.style));
            }
            if x.value != y.value {
                d.push("value".to_owned());
            }
            if (x.rectangle_width - y.rectangle_width).abs() > 1e-9 {
                d.push("rectangle_width".to_owned());
            }
            if !d.is_empty() {
                return format!("mtext[{}]", d.join(","));
            }
        }
        (EntityType::AttributeDefinition(x), EntityType::AttributeDefinition(y))
            if x.text_style != y.text_style =>
        {
            return format!("attdef[text_style({}->{})]", x.text_style, y.text_style);
        }
        _ => {}
    }
    "geometry/attributes".to_owned()
}

fn verify_touched_handles_readback(
    working: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), CadError> {
    for &h in &batch.deleted {
        if read.get_entity(h).is_some() {
            return Err(CadError::lossy_write_refused(format!(
                "readback resurrected deleted entity {:X}",
                h.value()
            )));
        }
    }
    for h in batch.modified.iter().copied().chain(batch.created_handles()) {
        let Some(expected) = working.get_entity(h) else {
            continue;
        };
        let Some(actual) = read.get_entity(h) else {
            return Err(CadError::lossy_write_refused(format!(
                "readback dropped edited/added entity {:X}",
                h.value()
            )));
        };
        if crate::text_decode::entity_has_invalid_coords(actual) {
            return Err(CadError::lossy_write_refused(format!(
                "readback produced invalid coords on edited/added entity {:X}",
                h.value()
            )));
        }
        if let Some(diff) = describe_entity_diff(working, read, expected, actual) {
            return Err(CadError::lossy_write_refused(format!(
                "readback altered edited/added entity {:X} {diff}",
                h.value()
            )));
        }
    }
    Ok(())
}

fn has_non_ascii_additions(working: &CadDocument, batch: &Batch) -> bool {
    batch
        .created_handles()
        .into_iter()
        .chain(batch.modified.iter().copied())
        .any(|h| {
            working.get_entity(h).is_some_and(|e| match e {
                EntityType::Text(t) => !t.value.is_ascii() || !t.common.layer.is_ascii(),
                EntityType::MText(m) => !m.value.is_ascii() || !m.common.layer.is_ascii(),
                EntityType::Table(tb) => {
                    !tb.common.layer.is_ascii()
                        || tb.rows
                            .iter()
                            .flat_map(|r| &r.cells)
                            .any(|c| !c.text_value().is_ascii())
                }
                _ => !e.common().layer.is_ascii(),
            })
        })
}

fn check_source_lossiness(
    allow_lossy: bool,
    probe: &crate::doc_loader::ProbeInfo,
    xref_status: &[crate::fidelity_ext::XrefStatusItem],
    degraded_reasons: &mut Vec<String>,
) -> Result<(), CadError> {
    if allow_lossy {
        crate::append_doc_degraded_reasons(degraded_reasons, probe, xref_status);
        if probe.unknown_entities > 0 {
            degraded_reasons.push(format!("source_unknown_entities({})", probe.unknown_entities));
        }
        if probe.invalid_entities > 0 {
            degraded_reasons.push(format!("source_invalid_entities({})", probe.invalid_entities));
        }
        let degen = probe.degenerate_entities_dropped();
        if degen > 0 {
            degraded_reasons.push(format!("source_degenerate_entities_dropped({degen})"));
        }
        let missing_xrefs = xref_status.iter().filter(|x| !x.found).count();
        if missing_xrefs > 0 {
            degraded_reasons.push(format!("xref_missing({missing_xrefs})"));
        }
        if !xref_status.is_empty() && missing_xrefs == 0 {
            degraded_reasons.push(format!("xref_present({})", xref_status.len()));
        }
        if crate::cad_trace::is_enabled() {
            crate::cad_trace::emit(
                "edit.gate",
                json!({
                    "allow_lossy": true,
                    "skipped_records": probe.skipped_records,
                    "recovered_errors": probe.recovered_errors,
                    "invalid_entities": probe.invalid_entities,
                    "unknown_entities": probe.unknown_entities,
                    "xref_count": xref_status.len(),
                }),
            );
        }
        return Ok(());
    }
    if crate::writeback::incomplete_source(probe) {
        return Err(CadError::lossy_write_refused(
            "source drawing contains unknown/recovered records; pass allow_lossy: true to opt in",
        ));
    }
    Ok(())
}

fn update_working_extents(
    working: &mut CadDocument,
    touched: &BTreeMap<Handle, Vec<Handle>>,
    allow_lossy: bool,
) -> Result<(), CadError> {
    layout_space::expand_extents(working, touched).map_err(CadError::invalid_args)?;
    if layout_space::changes_model(working, touched) {
        match session::fast_model_extents(working) {
            Ok([x0, y0, x1, y1]) => {
                let min = &mut working.header.model_space_extents_min;
                min.x = min.x.min(x0);
                min.y = min.y.min(y0);
                let max = &mut working.header.model_space_extents_max;
                max.x = max.x.max(x1);
                max.y = max.y.max(y1);
            }
            Err(_) if allow_lossy => {
                let model = layout_space::model(working).and_then(|model| touched.get(&model));
                expand_extents_incremental(working, model.map_or(&[], Vec::as_slice));
            }
            Err(e) => return Err(CadError::invalid_args(e)),
        }
    }
    Ok(())
}

fn verify_stage_readback(
    original: &CadDocument,
    working: &CadDocument,
    read: &CadDocument,
    ctx: &StageVerifyCtx<'_>,
) -> Result<(Value, BTreeSet<Handle>), CadError> {
    verify_touched_handles_readback(working, read, ctx.batch)?;
    if crate::cad_trace::is_enabled() {
        crate::cad_trace::emit(
            "edit.readback",
            json!({
                "allow_lossy": ctx.allow_lossy,
                "modified_count": ctx.batch.modified.len(),
                "created_count": ctx.batch.created_count(),
                "touched_verified": true,
            }),
        );
    }
    if ctx.allow_lossy {
        if !ctx.xref_status.is_empty() {
            let saved_refs = crate::fidelity_ext::collect_xref_status_rs(read, ctx.target);
            let changed_refs = ctx
                .xref_status
                .iter()
                .filter(|a| {
                    !saved_refs.iter().any(|b| {
                        a.block_name == b.block_name
                            && a.resolved_path == b.resolved_path
                            && a.blocked_by_sandbox == b.blocked_by_sandbox
                    })
                })
                .count();
            if changed_refs > 0 {
                ctx.degraded_reasons
                    .borrow_mut()
                    .push(format!("writeback_xref_resolution_changed({changed_refs})"));
            }
        }
        if let Err(e) = writeback::verify_doc_settings(working, read) {
            ctx.degraded_reasons
                .borrow_mut()
                .push(format!("doc_settings({e})"));
        }
        let fidelity = writeback::writeback_fidelity_report(working, read);
        if fidelity.lossy_entities_count > 0 {
            ctx.readback_lossy_entities.set(
                ctx.readback_lossy_entities
                    .get()
                    .saturating_add(fidelity.lossy_entities_count),
            );
        }
        if !fidelity.issues.is_empty() {
            ctx.degraded_reasons
                .borrow_mut()
                .push(format!("readback_diff({})", fidelity.issues.join(", ")));
        }
    } else {
        super::parameters::verify(working, read).map_err(CadError::lossy_write_refused)?;
        let issues = writeback::writeback_differences(working, read);
        if !issues.is_empty() {
            return Err(CadError::lossy_write_refused(issues.join(", ")));
        }
        writeback::verify_doc_settings(working, read)
            .map_err(|e| CadError::lossy_write_refused(e.to_string()))?;
    }
    super::transforms::verify_actions(&ctx.batch.actions, original, read)?;
    associative::verify_readback(original, working, read, ctx.batch)?;
    evidence::verify(original, working, read, ctx.batch, ctx.assertions)
        .map_err(CadError::invalid_args)
}

struct StageVerifyCtx<'a> {
    allow_lossy: bool,
    target: &'a Path,
    xref_status: &'a [crate::fidelity_ext::XrefStatusItem],
    batch: &'a Batch,
    assertions: &'a [evidence::Assertion],
    degraded_reasons: std::cell::RefCell<&'a mut Vec<String>>,
    readback_lossy_entities: std::cell::Cell<usize>,
}

fn finish_closed_world(
    file: &str,
    tx: &writeback::WritebackTransaction<'_>,
    facts: Option<&closed_world::Staged>,
    expected_changes: Option<&closed_world::Resolved>,
) -> Result<Option<Value>, CadError> {
    let Some((exp, facts)) = expected_changes.zip(facts) else {
        return Ok(None);
    };
    let staged_path = tx
        .staged_path()
        .ok_or_else(|| CadError::runtime("Writeback transaction missing staged file"))?;
    Ok(Some(closed_world::compare(file, staged_path, facts, exp)?))
}

struct EditOutcomeMeta<'a> {
    out: &'a str,
    format: String,
    input_snapshot: String,
    output_version: Option<String>,
    assertions_checked: usize,
    degraded_reasons: Vec<String>,
    preflight: writeback::PreflightOutcome,
    readback_lossy_entities: usize,
    closed_world: Option<Value>,
    scope: &'static str,
}

fn build_edit_response(
    req: &EditExtendedReq,
    working: &CadDocument,
    batch: Batch,
    impact: &Value,
    meta: EditOutcomeMeta<'_>,
) -> Value {
    let added_count = impact["added"].as_array().map_or(0, Vec::len);
    let modified_count = impact["modified"].as_array().map_or(0, Vec::len);
    let removed_count = impact["removed"].as_array().map_or(0, Vec::len);
    let sample_handles = batch.sample_handles(MAX_SAMPLE_HANDLES);
    let mut response = json!({
        "ok": true,
        "mode": "edit",
        "out_path": meta.output_version.as_ref().map(|_| meta.out),
        "format": meta.format,
        "published": meta.output_version.is_some(),
        "assertions_checked": meta.assertions_checked,
        "input_snapshot_version": meta.input_snapshot,
        "snapshot_version": meta.output_version,
        "readback_verified": true,
        "degraded": !meta.degraded_reasons.is_empty(),
        "degraded_reasons": meta.degraded_reasons,
        "omitted_arch_records": meta.preflight.omitted_arch_records,
        "lossy_entities_count": meta
            .preflight
            .omitted_entities_count
            .saturating_add(meta.readback_lossy_entities),
        "write_warnings": meta.preflight.write_warnings,
        "entities_created": batch.created_count(),
        "changes_count": batch.changes.len(),
        "impact_summary": {
            "added_count": added_count,
            "modified_count": modified_count,
            "removed_count": removed_count,
            "sample_handles": sample_handles,
        },
        "scope": meta.scope,
        "associations_updated": batch.associations_updated,
        "executed": true,
    });
    super::erase::report(&batch, &mut response);
    if req.include_entities && batch.created_count() <= MAX_RETURN_ITEMS {
        response["entities"] = batch.entities(working);
    } else {
        response["entities_omitted"] = json!(true);
    }
    if req.include_changes && batch.changes.len() <= MAX_RETURN_ITEMS {
        response["changes"] = Value::Array(batch.changes);
    }
    if req.include_impact {
        response["impact"] = impact.clone();
    }
    if let Some(cw) = meta.closed_world {
        response["closed_world"] = cw;
    }
    response
}

struct EditTraceMeta<'a> {
    out: &'a str,
    published: bool,
    degraded: bool,
    ops_count: usize,
    allow_lossy: bool,
    entities_created: usize,
    changes_count: usize,
    total_us: u64,
}

fn emit_edit_commit_trace(meta: EditTraceMeta<'_>) {
    if !crate::cad_trace::is_enabled() {
        return;
    }
    let out_short = crate::cad_trace::compact_path(meta.out);
    crate::cad_trace::emit(
        "edit.commit",
        json!({
            "out": out_short,
            "published": meta.published,
            "degraded": meta.degraded,
            "entities_created": meta.entities_created,
            "changes_count": meta.changes_count,
            "total_us": meta.total_us,
        }),
    );
    crate::cad_trace::record_step(
        "edit.commit",
        &format!("ops={},lossy={}", meta.ops_count, meta.allow_lossy),
        &format!("{out_short} deg={}", meta.degraded),
    );
}

struct StagePrepArgs<'a> {
    target: &'a Path,
    added_blocks: &'a HashSet<String>,
    dwg: bool,
    allow_lossy: bool,
}

fn prepare_working_for_stage(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &Batch,
    args: StagePrepArgs<'_>,
    degraded_reasons: &mut Vec<String>,
) -> Result<writeback::PreflightOutcome, CadError> {
    // Prove the edit itself left unrelated entities and pre-existing blocks untouched BEFORE
    // `prepare_document_for_write` runs `purge_dangling_handles` (which detaches COW pointers).
    verify_untouched_cow(original, working, batch, args.added_blocks)?;
    if crate::cad_trace::is_enabled() {
        crate::cad_trace::emit("edit.protect_cow", json!({ "cow_verified": true }));
    }
    let touched = layout_space::touched(original, working, batch);
    update_working_extents(working, &touched, args.allow_lossy)?;
    let non_ascii = has_non_ascii_additions(working, batch);
    let preflight = writeback::prepare_document_for_write(
        working,
        args.target,
        writeback::PreflightOptions {
            is_dwg_out: args.dwg,
            has_non_ascii_additions: non_ascii,
            allow_lossy_dwg: args.allow_lossy,
            strict_lossless: !args.allow_lossy,
        },
        degraded_reasons,
    )?;
    if crate::cad_trace::is_enabled() {
        crate::cad_trace::emit(
            "edit.preflight",
            json!({
                "allow_lossy": args.allow_lossy,
                "omitted_arch_records": preflight.omitted_arch_records,
                "omitted_entities_count": preflight.omitted_entities_count,
                "degraded_count": degraded_reasons.len(),
            }),
        );
    }
    Ok(preflight)
}

/// The JS editor can omit the type. Use the exact snapshot already checked
/// for this transaction, after resolving persistent targets.
fn enrich_edit_operations(doc: &CadDocument, ops: &mut [Value]) {
    for op in ops {
        let Some(name @ ("move" | "copy" | "rotate" | "scale" | "delete")) = op["op"].as_str() else {
            continue;
        };
        let moving = name == "move";
        let Some(entity) = op["handle_hex"].as_str()
            .and_then(|id| handle(id).ok())
            .and_then(|h| doc.get_entity(h))
        else { continue };
        if let Some(ins) = cad_kernel::as_insert(entity) {
            let etype_ok = op
                .get("etype")
                .and_then(Value::as_str)
                .is_none_or(|t| t.eq_ignore_ascii_case("INSERT"));
            if etype_ok {
                if op.get("block").is_none() {
                    op["block"] = json!(ins.block_name);
                }
                if moving {
                    op["op"] = json!("move_insert");
                    if let Some(fields) = op.as_object_mut() {
                        fields.remove("etype");
                    }
                } else if op.get("etype").is_none() {
                    op["etype"] = json!(entity.as_entity().entity_type());
                }
            }
            continue;
        }
        if op.get("etype").is_none() {
            op["etype"] = json!(entity.as_entity().entity_type());
        }
    }
}

fn apply_batch_with_trace(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &mut Batch,
    ops: Vec<Value>,
    strict_dwg: bool,
) -> Result<usize, CadError> {
    let ops_count = ops.len();
    let t_apply = std::time::Instant::now();
    batch.apply_edit(original, working, ops, strict_dwg)?;
    if crate::cad_trace::is_enabled() {
        crate::cad_trace::emit(
            "edit.apply",
            json!({
                "ops_count": ops_count,
                "created_count": batch.created_count(),
                "modified_count": batch.modified.len(),
                "deleted_count": batch.deleted.len(),
                "elapsed_us": t_apply.elapsed().as_micros() as u64,
            }),
        );
    }
    Ok(ops_count)
}

fn resolve_source_doc(
    file: &str,
    source: &Path,
    preloaded: Option<(std::sync::Arc<crate::doc_loader::CachedCadDoc>, crate::cache_version::FileVersion)>,
) -> Result<(std::sync::Arc<crate::doc_loader::CachedCadDoc>, crate::cache_version::FileVersion), CadError> {
    match preloaded {
        Some((c, v)) => {
            let fresh = crate::cache_version::FileVersion::read(source, Some(v))?;
            if !v.same_content(fresh) {
                return Err(CadError::input_changed("drawing changed since open, reopen before editing"));
            }
            Ok((c, fresh))
        }
        None => {
            let (c, _, v) = crate::doc_loader::load_versioned_doc(file, None)?;
            Ok((c, v))
        }
    }
}

fn collect_allowed_invalid_handles(
    original: &CadDocument,
    batch: &Batch,
    allow_lossy: bool,
    degraded_reasons: &mut Vec<String>,
) -> Option<HashSet<Handle>> {
    if !allow_lossy {
        return None;
    }
    let mut set = HashSet::new();
    for ent in original.entities() {
        let h = ent.common().handle;
        if crate::text_decode::entity_has_invalid_coords(ent)
            && !batch.modified.contains(&h)
            && !batch.deleted.contains(&h)
        {
            set.insert(h);
        }
    }
    if !set.is_empty() {
        degraded_reasons.push(format!("source_invalid_entities_preserved({})", set.len()));
    }
    Some(set)
}

fn apply_new_tables(
    working: &mut CadDocument,
    batch: &mut Batch,
    layers: Vec<LayerSpec>,
    blocks: Vec<Block>,
    limits: (usize, usize),
) -> Result<HashSet<String>, CadError> {
    add_new_layers(working, layers)?;
    add_new_blocks(working, batch, blocks, limits.0, limits.1)
}

fn validate_edit_paths<'a>(file: &str, out: &'a str) -> Result<(&'a Path, String), CadError> {
    let (target, format) = new_target(out).map_err(CadError::invalid_args)?;
    if !Path::new(file)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(&format))
    {
        return Err(CadError::invalid_args(
            "edits require the same input and output format",
        ));
    }
    Ok((target, format))
}

struct SourceChecks {
    refs: super::xref_guard::HostRefs,
    xref_status: Vec<crate::fidelity_ext::XrefStatusItem>,
    degraded_reasons: Vec<String>,
}

impl EditExtendedReq {
    fn parse(spec: &Value) -> Result<Self, CadError> {
        Self::deserialize(spec).map_err(|e| CadError::invalid_args(format!("edit: {e}")))
    }

    fn is_allow_lossy(&self) -> bool {
        !self.strict && self.allow_lossy.unwrap_or(true)
    }
}

#[derive(Default)]
struct DetachedFallback {
    modified: HashSet<Handle>,
    detached_hatches: HashSet<Handle>,
    detached_objects: BTreeSet<Handle>,
    count: usize,
}

fn has_explicit_reject_policy(ops: &[Value]) -> bool {
    ops.iter().any(|op| op["on_association"] == "reject")
}

fn try_auto_reconnect_ops(ops: &[Value]) -> Option<Vec<Value>> {
    let [op] = ops else { return None };
    if op["op"] == "move" && op["etype"] == "LINE" && op.get("on_association").is_none() {
        let mut next = op.clone();
        next["on_association"] = json!("reconnect");
        return Some(vec![next]);
    }
    None
}

/// A `set` of looks, hatch fill, or what moves no point of a curve. It never needs a link
/// detached, even when another operation of the edit does.
fn keeps_geometry(op: &Value) -> bool {
    const LOOKS: [&str; 9] = [
        "op", "handle_hex", "id", "layer", "lineweight", "color", "linetype", "transparency",
        "linetype_scale",
    ];
    // Widths, linetype generation and the stored tolerance of a fit leave the curve in place.
    const SHAPE_KEPT: [&str; 3] = ["constant_width", "plinegen", "fit_tolerance"];
    let kept = |k: &str, v: &Value| {
        LOOKS.contains(&k)
            || SHAPE_KEPT.contains(&k)
            || super::derive::FILL_FIELDS.contains(&k)
            || k == "vertex_edits" && super::derive::pedit::only_widths(v)
    };
    op["op"] == "set" && op.as_object().is_some_and(|o| o.iter().all(|(k, v)| kept(k, v)))
}

fn collect_op_target_handles(ops: &[Value]) -> BTreeSet<Handle> {
    let mut out = BTreeSet::new();
    for op in ops.iter().filter(|op| !keeps_geometry(op)) {
        if let Some(h) = op["handle_hex"].as_str().and_then(|s| handle(s).ok()) {
            out.insert(h);
        }
        if let Some(arr) = op["handles"].as_array() {
            for item in arr {
                if let Some(h) = item.as_str().and_then(|s| handle(s).ok()) {
                    out.insert(h);
                }
            }
        }
    }
    out
}

fn detach_single_hatch(working: &mut CadDocument, hatch_h: Handle, out: &mut DetachedFallback) {
    let reactor_holders: Vec<Handle> = working
        .entities()
        .filter(|e| e.common().reactors.contains(&hatch_h))
        .map(|e| e.common().handle)
        .collect();
    let Some(EntityType::Hatch(h)) = working.get_entity_mut(hatch_h) else {
        return;
    };
    let mut boundaries = Vec::new();
    for path in &mut h.paths {
        boundaries.extend(path.boundary_handles.drain(..));
    }
    let was_assoc = h.is_associative;
    if !was_assoc && boundaries.is_empty() && reactor_holders.is_empty() {
        return;
    }
    h.is_associative = false;
    h.common.raw_record = None;
    let mut all_holders: BTreeSet<Handle> = boundaries.into_iter().collect();
    all_holders.extend(reactor_holders);
    for bh in all_holders {
        if let Some(ent) = working.get_entity_mut(bh) {
            let c = ent.common_mut();
            c.reactors.retain(|&r| r != hatch_h);
            c.raw_record = None;
            out.modified.insert(bh);
        }
    }
    out.modified.insert(hatch_h);
    out.detached_hatches.insert(hatch_h);
    out.count = out.count.saturating_add(1);
}

fn detach_single_dimassoc(working: &mut CadDocument, assoc_h: Handle, out: &mut DetachedFallback) {
    let Some(data) = super::dim_links::data(working, assoc_h) else {
        return;
    };
    let dim_h = data.dimension;
    let refs: Vec<Handle> = data
        .references
        .iter()
        .flat_map(|slot| slot.iter())
        .flat_map(super::dim_links::supports)
        .collect();
    let dict = working
        .get_entity(dim_h)
        .and_then(|e| e.common().xdictionary_handle);
    if let Some(dim) = working.get_entity_mut(dim_h) {
        let c = dim.common_mut();
        c.xdictionary_handle = None;
        c.reactors.retain(|&r| r != assoc_h);
        c.raw_record = None;
        out.modified.insert(dim_h);
    }
    for rh in refs {
        if let Some(ent) = working.get_entity_mut(rh) {
            let c = ent.common_mut();
            c.reactors.retain(|&r| r != assoc_h);
            c.raw_record = None;
            out.modified.insert(rh);
        }
    }
    if working.objects.remove(&assoc_h).is_some() {
        out.detached_objects.insert(assoc_h);
    }
    if let Some(dh) = dict {
        if working.objects.remove(&dh).is_some() {
            out.detached_objects.insert(dh);
        }
    }
    out.count = out.count.saturating_add(1);
}

fn detach_associations_for_targets(
    working: &mut CadDocument,
    targets: &BTreeSet<Handle>,
) -> DetachedFallback {
    let mut hatches = BTreeSet::new();
    let mut dim_assocs = BTreeSet::new();
    for &t in targets {
        if let Some(EntityType::Hatch(h)) = working.get_entity(t) {
            if h.is_associative || h.paths.iter().any(|p| !p.boundary_handles.is_empty()) {
                hatches.insert(t);
            }
        }
        if let Some(ent) = working.get_entity(t) {
            for &r in &ent.common().reactors {
                if matches!(working.get_entity(r), Some(EntityType::Hatch(_))) {
                    hatches.insert(r);
                } else if super::dim_links::data(working, r).is_some() {
                    dim_assocs.insert(r);
                }
            }
        }
    }
    let mut out = DetachedFallback::default();
    for hh in hatches {
        detach_single_hatch(working, hh, &mut out);
    }
    for ah in dim_assocs {
        detach_single_dimassoc(working, ah, &mut out);
    }
    out
}

fn apply_batch_with_fallback(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &mut Batch,
    ops: Vec<Value>,
    opts: (bool, bool, usize, usize),
) -> Result<(usize, Vec<String>), CadError> {
    let (dwg, allow_lossy, ent_cap, geom_budget) = opts;
    if !allow_lossy || has_explicit_reject_policy(&ops) {
        let probe_ops = ops.clone();
        let n = apply_batch_with_trace(original, working, batch, ops, dwg)
            .map_err(|e| super::blocked::attach_if_any(original, &probe_ops, e))?;
        return Ok((n, Vec::new()));
    }
    let base_working = working.clone();
    let first_err = match apply_batch_with_trace(original, working, batch, ops.clone(), dwg) {
        Ok(n) => return Ok((n, Vec::new())),
        Err(e) => e,
    };
    if let Some(reconnect_ops) = try_auto_reconnect_ops(&ops) {
        let mut w_retry = base_working.clone();
        let mut b_retry = Batch::with_limits(ent_cap, geom_budget);
        if let Ok(n) =
            apply_batch_with_trace(original, &mut w_retry, &mut b_retry, reconnect_ops, dwg)
        {
            *working = w_retry;
            *batch = b_retry;
            return Ok((n, vec!["association_reconnected_auto(1)".to_owned()]));
        }
    }
    let targets = collect_op_target_handles(&ops);
    let mut w_clean = base_working;
    let detached = detach_associations_for_targets(&mut w_clean, &targets);
    if detached.count == 0 {
        return Err(super::blocked::attach_if_any(original, &ops, first_err));
    }
    let detached_base = w_clean.clone();
    let mut b_clean = Batch::with_limits(ent_cap, geom_budget);
    let probe_ops = ops.clone();
    let n = apply_batch_with_trace(&detached_base, &mut w_clean, &mut b_clean, ops, dwg)
        .map_err(|e| super::blocked::attach_if_any(&detached_base, &probe_ops, e))?;
    b_clean.modified.extend(detached.modified);
    b_clean.detached_hatches.extend(detached.detached_hatches);
    b_clean.detach.objects.extend(detached.detached_objects);
    *working = w_clean;
    *batch = b_clean;
    Ok((
        n,
        vec![format!("association_detached_fallback({})", detached.count)],
    ))
}

pub(crate) fn edit_extended_cli_compat(
    file: &str,
    spec: &Value,
    out: &str,
    strict_flag: bool,
) -> Result<Value, CadError> {
    let obj = spec
        .as_object()
        .ok_or_else(|| CadError::invalid_args("edit: spec must be a JSON object"))?;
    // Let serde validate both spellings before applying the CLI override.
    let mut req = EditExtendedReq::parse(spec)?;
    req.strict |= strict_flag;
    req.include_entities |= !obj.contains_key("include_entities");
    req.include_changes |= !obj.contains_key("include_changes");
    req.include_impact |= !obj.contains_key("include_impact");
    execute_extended_edit(file, req, out, &ProtectSpec::default(), None)
}

fn prepare_source(
    req: &EditExtendedReq,
    cached: &crate::doc_loader::CachedCadDoc,
    (source, target): (&Path, &Path),
    version: crate::cache_version::FileVersion,
    dwg: bool,
) -> Result<SourceChecks, CadError> {
    let allow_lossy = req.is_allow_lossy();
    let mut xref_status = crate::fidelity_ext::collect_xref_status_rs(&cached.doc, source);
    let mut degraded_reasons = Vec::new();
    check_source_lossiness(allow_lossy, &cached.probe, &xref_status, &mut degraded_reasons)?;
    let refs = if allow_lossy {
        if req.snapshot_version != version.token() {
            crate::cache_version::verify_file_snapshot_version_typed(
                source,
                Some(&req.snapshot_version),
            )?;
        }
        super::xref_guard::HostRefs::default()
    } else {
        let refs = super::xref_guard::HostRefs::capture(
            &cached.doc,
            source,
            target,
            std::mem::take(&mut xref_status),
        )?;
        refs.check_snapshot(version, &req.snapshot_version)?;
        writeback::inventory::before_edit(source, &cached.doc, dwg)?;
        refs
    };
    Ok(SourceChecks {
        refs,
        xref_status,
        degraded_reasons,
    })
}

pub(crate) fn edit_extended_with_cached(
    file: &str,
    spec: &Value,
    out: &str,
    protect: &ProtectSpec,
    preloaded: Option<(std::sync::Arc<crate::doc_loader::CachedCadDoc>, crate::cache_version::FileVersion)>,
) -> Result<Value, CadError> {
    execute_extended_edit(file, EditExtendedReq::parse(spec)?, out, protect, preloaded)
}

fn execute_extended_edit(
    file: &str,
    mut req: EditExtendedReq,
    out: &str,
    protect: &ProtectSpec,
    preloaded: Option<(std::sync::Arc<crate::doc_loader::CachedCadDoc>, crate::cache_version::FileVersion)>,
) -> Result<Value, CadError> {
    let t_edit = std::time::Instant::now();
    let allow_lossy = req.is_allow_lossy();
    let (_, ent_cap, geom_budget) = validate_request(&req)?;
    let (target, format) = validate_edit_paths(file, out)?;
    let source = Path::new(file);
    let (cached, version) = resolve_source_doc(file, source, preloaded)?;
    let (probe, original, dwg) = (&cached.probe, &cached.doc, format == "dwg");
    let SourceChecks { refs, xref_status, mut degraded_reasons } =
        prepare_source(&req, &cached, (source, target), version, dwg)?;
    let estimate = crate::doc_loader::estimate_doc_bytes_for_doc(probe.file_size_bytes, original);
    let _working_budget = crate::memory_budget::reserve(
        "edit working copy",
        estimate.saturating_add(req.operations.len().saturating_mul(256)),
    )?;
    let mut working = (**original).clone();
    check_cancelled()?;
    let mut batch = Batch::with_limits(ent_cap, geom_budget);
    batch.targets = super::lineage::Targets::prepare(original, version, &mut req.operations)?;
    enrich_edit_operations(original, &mut req.operations);
    super::settings::apply_edit_text_styles(
        &mut working,
        req.font_file.as_deref(),
        req.bigfont_file.as_deref(),
        std::mem::take(&mut req.text_styles),
    )?;
    super::dimensions::add_styles(&mut working, std::mem::take(&mut req.dimension_styles))?;
    properties::add_linetypes(&mut working, &mut batch, std::mem::take(&mut req.linetypes))?;
    let added_blocks = apply_new_tables(
        &mut working, &mut batch, std::mem::take(&mut req.layers),
        std::mem::take(&mut req.blocks), (ent_cap, geom_budget),
    )?;
    let (ops_count, assoc_notes) = apply_batch_with_fallback(
        original, &mut working, &mut batch,
        std::mem::take(&mut req.operations), (dwg, allow_lossy, ent_cap, geom_budget),
    )?;
    degraded_reasons.extend(assoc_notes);
    if !allow_lossy {
        batch.refuse_losses()?;
    }
    degraded_reasons.append(&mut batch.losses);
    super::lineage::append(&mut working, Some(version), std::mem::take(&mut batch.lineage))?;
    check_prewrite_protect(original, &working, &batch, protect)?;
    if !allow_lossy {
        writeback::check_encoding(&working, dwg)?;
    }
    let preflight = prepare_working_for_stage(
        original, &mut working, &batch,
        StagePrepArgs { target, added_blocks: &added_blocks, dwg, allow_lossy },
        &mut degraded_reasons,
    )?;
    check_protected_entities_survive_preflight(original, &working, protect)?;
    refs.verify(original, &working)?;
    let mut expected_changes = req.expected_changes.as_ref().map(|e| e.resolve(&batch)).transpose()?;
    let mut facts = expected_changes.as_ref().map(|_| closed_world::Staged::before(original, &working, &batch));
    let mut impact = Value::Null;
    let mut tx = writeback::WritebackTransaction::new(target, dwg, writeback::PublishMode::CreateNew)
        .with_source(source, Some(version))
        .with_edit_source((!allow_lossy || !batch.annotation_labels.is_empty()).then_some(original), &batch.annotation_labels)?;
    let allowed_invalid = collect_allowed_invalid_handles(original, &batch, allow_lossy, &mut degraded_reasons);
    let vctx = StageVerifyCtx {
        allow_lossy, target, xref_status: &xref_status, batch: &batch, assertions: &req.assertions,
        degraded_reasons: std::cell::RefCell::new(&mut degraded_reasons),
        readback_lossy_entities: std::cell::Cell::new(0),
    };
    let encode_budget = crate::memory_budget::reserve("edit encode buffer", estimate)?;
    tx.stage_document_with_encode_budget(&working, allowed_invalid.as_ref(), Some(encode_budget), |read| {
        refs.verify(original, read)?;
        let (verified, modified) = verify_stage_readback(original, &working, read, &vctx)?;
        impact = verified;
        if let Some(exp) = &mut expected_changes { exp.observe(original, read, &batch)?; }
        if let Some(facts) = &mut facts { facts.read(read, modified); }
        Ok(())
    })?;
    let readback_lossy_entities = vctx.readback_lossy_entities.get();
    drop(vctx);
    let closed_world = finish_closed_world(file, &tx, facts.as_ref(), expected_changes.as_ref())?;
    let output_version = refs.finish(tx, original, target, req.dry_run)?;
    super::lineage::trace_edit(&working, &batch, output_version.is_some(), true);
    emit_edit_commit_trace(EditTraceMeta {
        out, published: output_version.is_some(), degraded: !degraded_reasons.is_empty(),
        ops_count, allow_lossy, entities_created: batch.created_count(),
        changes_count: batch.changes.len(), total_us: t_edit.elapsed().as_micros() as u64,
    });
    let scope =
        layout_space::scope(&working, &batch, &layout_space::touched(original, &working, &batch));
    let mut response = build_edit_response(
        &req,
        &working,
        batch,
        &impact,
        EditOutcomeMeta {
            out,
            format,
            input_snapshot: req.snapshot_version.clone(),
            output_version,
            assertions_checked: req.assertions.len(),
            degraded_reasons,
            preflight,
            readback_lossy_entities,
            closed_world,
            scope,
        },
    );
    refs.report(&mut response);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_extended_adds_layer_entity_enforces_protect_and_returns_summary() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("base.dxf");
        let base_spec = json!({
            "units": "mm",
            "layers": [{ "name": "WALL", "color": 1 }],
            "entities": [{ "type": "line", "layer": "WALL", "from": [0.0, 0.0], "to": [100.0, 0.0] }],
        });
        let created = crate::drawing::create(&base_spec, &src.to_string_lossy()).unwrap();
        let snap = created["snapshot_version"].as_str().unwrap().to_owned();

        // Pre-write protect rejects adding onto protected layer without creating output file.
        let blocked_out = td.path().join("blocked.dxf");
        let blocked_req = json!({
            "snapshot_version": snap,
            "operations": [{ "op": "add", "type": "line", "layer": "WALL", "from": [0.0, 10.0], "to": [10.0, 10.0] }],
        });
        let err = edit_extended(
            &src.to_string_lossy(),
            &blocked_req,
            &blocked_out.to_string_lossy(),
            &ProtectSpec {
                layers: vec!["WALL".into()],
                handles: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(
            err.contains("COACH_PROTECTED_GEOMETRY_MODIFIED"),
            "unexpected err: {err}"
        );
        assert!(!blocked_out.exists(), "blocked edit must not write output file");

        // Adding a new layer + line succeeds and returns summary-only by default.
        let ok_out = td.path().join("edited.dxf");
        let ok_req = json!({
            "snapshot_version": snap,
            "layers": [{ "name": "PIPE", "color": 3 }],
            "operations": [{ "op": "add", "type": "line", "layer": "PIPE", "from": [0.0, 20.0], "to": [50.0, 20.0] }],
        });
        let res = edit_extended(
            &src.to_string_lossy(),
            &ok_req,
            &ok_out.to_string_lossy(),
            &ProtectSpec {
                layers: vec!["WALL".into()],
                handles: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["entities_created"], 1);
        assert_eq!(res["readback_verified"], true);
        assert_eq!(res["entities_omitted"], true);
        assert!(res.get("changes").is_none());
    }

    #[test]
    fn edit_extended_adds_a_dimension_style_before_the_operations() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("base.dxf");
        let line = json!({ "type": "line", "layer": "0", "from": [0, 0], "to": [100, 0] });
        let created =
            crate::drawing::create(&json!({ "units": "mm", "entities": [line] }), &src.to_string_lossy())
                .unwrap();
        let out = td.path().join("styled.dxf");
        let req = json!({
            "snapshot_version": created["snapshot_version"],
            "dimension_styles": [{ "name": "Plan", "text_height": 2.5 }],
            "operations": [{ "op": "add", "type": "dimension", "layer": "0", "axis": "x",
                "from": [0, 0], "to": [100, 0], "offset": 20, "style": "Plan" }],
        });
        edit_extended(&src.to_string_lossy(), &req, &out.to_string_lossy(), &ProtectSpec::default())
            .unwrap();
        let doc = acadrust::DxfReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(doc.dim_styles.get("Plan").unwrap().dimtxt, 2.5);
    }

    #[test]
    fn edit_extended_changes_the_draw_order_except_of_protected_objects() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("base.dxf");
        let line = json!({ "type": "line", "layer": "0", "from": [0, 0], "to": [100, 0] });
        let created = crate::drawing::create(
            &json!({ "units": "mm", "entities": [line, line] }),
            &src.to_string_lossy(),
        )
        .unwrap();
        let last = created["entities"][1]["handle_hex"].as_str().unwrap();
        let req = json!({
            "snapshot_version": created["snapshot_version"],
            "operations": [{ "op": "draw_order", "handles": [last], "to": "back" }],
        });
        let edit = |name: &str, protect: &ProtectSpec| {
            let out = td.path().join(name);
            edit_extended(&src.to_string_lossy(), &req, &out.to_string_lossy(), protect)
        };
        let protect = ProtectSpec { layers: Vec::new(), handles: vec![last.to_owned()] };
        let err = edit("protected.dxf", &protect).unwrap_err();
        assert!(err.contains("COACH_PROTECTED_GEOMETRY_MODIFIED"), "{err}");
        edit("ordered.dxf", &ProtectSpec::default()).unwrap();
    }

    #[test]
    fn edit_extended_adds_linetypes_before_the_layers_that_use_them() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("base.dxf");
        let line = json!({ "type": "line", "layer": "0", "from": [0, 0], "to": [100, 0] });
        let created =
            crate::drawing::create(&json!({ "units": "mm", "entities": [line] }), &src.to_string_lossy())
                .unwrap();
        let out = td.path().join("dashed.dxf");
        let req = json!({
            "snapshot_version": created["snapshot_version"],
            "linetypes": [{ "name": "HIDDEN", "pattern": [6, -3] }],
            "layers": [{ "name": "PIPE", "linetype": "HIDDEN" }],
            "operations": [{ "op": "add", "type": "line", "layer": "PIPE", "from": [0, 9], "to": [9, 9] }],
        });
        edit_extended(&src.to_string_lossy(), &req, &out.to_string_lossy(), &ProtectSpec::default())
            .unwrap();
        let doc = acadrust::DxfReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(doc.layers.get("PIPE").unwrap().line_type, "HIDDEN");
        assert_eq!(doc.line_types.get("HIDDEN").unwrap().elements.len(), 2);
    }

    #[test]
    fn strict_edit_accepts_real_anonymous_blocks_and_empty_block_name_dims() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let td = tempfile::tempdir().unwrap();
        for rel in [
            "public_dwgs/title_block-iso.dwg",
            "public_dwgs/blocks_and_tables_-_metric.dwg",
            "torture_master.dxf",
        ] {
            let src = fixtures.join(rel);
            if !src.exists() {
                continue;
            }
            let ext = src.extension().unwrap().to_string_lossy();
            let (_, _, ver) = crate::doc_loader::load_versioned_doc(&src.to_string_lossy(), None)
                .unwrap();
            let out = td.path().join(format!(
                "strict_{}.{ext}",
                src.file_stem().unwrap().to_string_lossy()
            ));
            let req = json!({
                "snapshot_version": ver.token(),
                "allow_lossy": false,
                "layers": [{ "name": "AI_STR_TEST", "color": 1 }],
                "operations": [{ "op": "add", "type": "line", "layer": "AI_STR_TEST", "from": [0.0, 0.0], "to": [10.0, 0.0] }],
            });
            let res = edit_extended(
                &src.to_string_lossy(),
                &req,
                &out.to_string_lossy(),
                &ProtectSpec::default(),
            )
            .unwrap_or_else(|e| panic!("strict edit failed on {rel}: {e}"));
            assert_eq!(res["ok"], true);
            assert_eq!(res["degraded"], false, "unexpected degradation on {rel}");
        }
    }

    #[test]
    fn allow_lossy_reports_degraded_for_missing_xref() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/public_dwgs/xref_office/new-office-layout-with-xref.dwg");
        if !src.exists() {
            return;
        }
        let td = tempfile::tempdir().unwrap();
        let isolated = td.path().join("host.dwg");
        std::fs::copy(&src, &isolated).unwrap();
        let (_, _, ver) =
            crate::doc_loader::load_versioned_doc(&isolated.to_string_lossy(), None).unwrap();
        let out = td.path().join("host_out.dwg");
        let req = json!({
            "snapshot_version": ver.token(),
            "allow_lossy": true,
            "layers": [{ "name": "AI_XR_TEST", "color": 2 }],
            "operations": [{ "op": "add", "type": "line", "layer": "AI_XR_TEST", "from": [0.0, 0.0], "to": [10.0, 0.0] }],
        });
        let res = edit_extended(
            &isolated.to_string_lossy(),
            &req,
            &out.to_string_lossy(),
            &ProtectSpec::default(),
        )
        .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["degraded"], true, "missing xref must report degraded=true");
        let reasons = res["degraded_reasons"].to_string();
        assert!(reasons.contains("xref_missing"), "unexpected reasons: {reasons}");
    }

    #[test]
    fn allow_lossy_preserves_preexisting_invalid_handle_but_blocks_equal_count_masking() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("dirty.dxf");
        let mut doc = CadDocument::new();
        let bad_line = acadrust::entities::Line::from_coords(1e20, 0.0, 0.0, 1e20 + 10.0, 0.0, 0.0);
        let bad_h = doc.add_entity(EntityType::Line(bad_line)).unwrap();
        let good_line = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(good_line)).unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(&src).unwrap();

        let (_, _, ver) =
            crate::doc_loader::load_versioned_doc(&src.to_string_lossy(), None).unwrap();
        // 1. Adding a valid line under allow_lossy preserves bad_h cleanly with degraded flag.
        let ok_out = td.path().join("dirty_ok.dxf");
        let ok_req = json!({
            "snapshot_version": ver.token(),
            "allow_lossy": true,
            "operations": [{ "op": "add", "type": "line", "from": [0.0, 5.0], "to": [10.0, 5.0] }],
        });
        let res = edit_extended(
            &src.to_string_lossy(),
            &ok_req,
            &ok_out.to_string_lossy(),
            &ProtectSpec::default(),
        )
        .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["degraded"], true);
        assert!(
            res["degraded_reasons"]
                .to_string()
                .contains("source_invalid_entities_preserved(1)"),
            "reasons={}",
            res["degraded_reasons"]
        );

        // 2. Deleting bad_h while trying to add a NEW invalid coordinate (1 -> 1) MUST be rejected.
        let mask_out = td.path().join("dirty_mask.dxf");
        let mask_req = json!({
            "snapshot_version": ver.token(),
            "allow_lossy": true,
            "operations": [
                { "op": "delete", "handle_hex": format!("{:X}", bad_h.value()), "etype": "LINE" },
                { "op": "add", "type": "line", "from": [1e20, 0.0], "to": [1e20 + 5.0, 0.0] }
            ],
        });
        assert!(
            edit_extended(
                &src.to_string_lossy(),
                &mask_req,
                &mask_out.to_string_lossy(),
                &ProtectSpec::default(),
            )
            .is_err(),
            "equal-count invalid replacement must be rejected"
        );
        // 3. Direct writeback policy check also refuses a different invalid handle even at equal count.
        let mut reread = doc.clone();
        let new_bad = acadrust::entities::Line::from_coords(1e20, 1.0, 0.0, 1e20 + 1.0, 1.0, 0.0);
        let new_bad_h = reread.add_entity(EntityType::Line(new_bad)).unwrap();
        let mut allowed = HashSet::new();
        allowed.insert(bad_h);
        let probe = crate::doc_loader::ProbeInfo {
            invalid_entities: 1,
            ..Default::default()
        };
        let err = crate::writeback::check_readback_invalid_policy(&reread, &probe, Some(&allowed))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!("{:X}", new_bad_h.value())),
            "unexpected err: {err}"
        );
    }

    #[test]
    fn protect_handles_0x_prefix_and_layer_move_and_readback_strict_geometry() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("prot.dxf");
        let base_spec = json!({
            "units": "mm",
            "layers": [{ "name": "PROT", "color": 1 }, { "name": "FREE", "color": 3 }],
            "entities": [
                { "type": "line", "layer": "FREE", "from": [0.0, 0.0], "to": [10.0, 0.0] },
                { "type": "line", "layer": "FREE", "from": [0.0, 5.0], "to": [10.0, 5.0] }
            ],
        });
        let created = crate::drawing::create(&base_spec, &src.to_string_lossy()).unwrap();
        let snap = created["snapshot_version"].as_str().unwrap().to_owned();
        let h0 = created["entities"][0]["handle_hex"].as_str().unwrap().to_owned();

        // 1. 0x-prefixed protect handle MUST block delete.
        let req_del = json!({
            "snapshot_version": snap,
            "operations": [{ "op": "delete", "handle_hex": h0, "etype": "LINE" }],
        });
        let err_0x = edit_extended(
            &src.to_string_lossy(),
            &req_del,
            &td.path().join("out_0x.dxf").to_string_lossy(),
            &ProtectSpec {
                layers: Vec::new(),
                handles: vec![format!("0x{h0}")],
            },
        )
        .unwrap_err();
        assert!(err_0x.contains("COACH_PROTECTED_GEOMETRY_MODIFIED"), "got: {err_0x}");

        // 2. Malformed protect handle MUST error instead of silently disabling protection.
        let err_bad = edit_extended(
            &src.to_string_lossy(),
            &req_del,
            &td.path().join("out_bad.dxf").to_string_lossy(),
            &ProtectSpec {
                layers: Vec::new(),
                handles: vec!["not_hex!".into()],
            },
        )
        .unwrap_err();
        assert!(err_bad.contains("invalid protect handle"), "got: {err_bad}");

        // 3. Moving an unprotected entity ONTO a protected layer MUST be rejected.
        let req_move_layer = json!({
            "snapshot_version": snap,
            "operations": [{ "op": "set", "handle_hex": h0, "layer": "PROT" }],
        });
        let err_layer = edit_extended(
            &src.to_string_lossy(),
            &req_move_layer,
            &td.path().join("out_layer.dxf").to_string_lossy(),
            &ProtectSpec {
                layers: vec!["PROT".into()],
                handles: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(err_layer.contains("COACH_PROTECTED_GEOMETRY_MODIFIED"), "got: {err_layer}");

        // 4. verify_touched_handles_readback catches geometry alteration on allow_lossy.
        let (cached, _, _) = crate::doc_loader::load_versioned_doc(&src.to_string_lossy(), None).unwrap();
        let h_parsed = handle(&h0).unwrap();
        let mut altered = (*cached.doc).clone();
        if let Some(EntityType::Line(ln)) = altered.get_entity_mut(h_parsed) {
            ln.end.x = 999.0;
        }
        let mut batch = Batch::new();
        batch.modified.insert(h_parsed);
        assert!(verify_touched_handles_readback(&cached.doc, &altered, &batch).is_err());

        // 5. Cumulative block entity count respects max_entities.
        let mut doc = CadDocument::new();
        let mut b2 = Batch::new();
        let blocks = vec![
            Block {
                name: "BLK1".into(),
                base_point: None,
                entities: vec![
                    serde_json::from_value(json!({"type": "line", "from": [0.0, 0.0], "to": [1.0, 0.0]})).unwrap(),
                    serde_json::from_value(json!({"type": "line", "from": [0.0, 1.0], "to": [1.0, 1.0]})).unwrap(),
                ],
            },
            Block {
                name: "BLK2".into(),
                base_point: None,
                entities: vec![
                    serde_json::from_value(json!({"type": "line", "from": [0.0, 2.0], "to": [1.0, 2.0]})).unwrap(),
                ],
            },
        ];
        assert!(add_new_blocks(&mut doc, &mut b2, blocks, 2, 1000).is_err());
    }

    #[test]
    fn r14_lineweight_normalization_only_allows_bylayer_to_zero_on_ac1014() {
        let mut exp = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        exp.common.line_weight = acadrust::types::LineWeight::ByLayer;
        let mut act = exp.clone();
        act.common.line_weight = acadrust::types::LineWeight::Value(0);
        let exp_e = EntityType::Line(exp.clone());
        let act_e = EntityType::Line(act.clone());

        let mut w_doc = CadDocument::new();
        w_doc.version = acadrust::DxfVersion::AC1014;
        let mut r_r14 = CadDocument::new();
        r_r14.version = acadrust::DxfVersion::AC1014;
        assert!(describe_entity_diff(&w_doc, &r_r14, &exp_e, &act_e).is_none());

        let mut r_r2000 = CadDocument::new();
        r_r2000.version = acadrust::DxfVersion::AC1015;
        assert!(describe_entity_diff(&w_doc, &r_r2000, &exp_e, &act_e)
            .is_some_and(|d| d.contains("line_weight")));

        let mut exp_thick = exp;
        exp_thick.common.line_weight = acadrust::types::LineWeight::Value(50);
        assert!(describe_entity_diff(&w_doc, &r_r14, &EntityType::Line(exp_thick), &act_e)
            .is_some_and(|d| d.contains("line_weight")));
    }

    #[test]
    fn text_entities_canonicalize_style_table_casing_on_dwg_roundtrip() {
        for table_name in ["STANDARD", "standard"] {
            let mut doc = CadDocument::new();
            doc.version = acadrust::DxfVersion::AC1027;
            if let Some(s) = doc.text_styles.get_mut("Standard") {
                s.name = table_name.to_owned();
            }
            let td = tempfile::tempdir().unwrap();
            let src = td.path().join("src.dwg");
            let out = td.path().join("out.dwg");
            acadrust::DwgWriter::write_to_file(&src, &doc).unwrap();
            let (cached, _, ver) =
                crate::doc_loader::load_versioned_doc(&src.to_string_lossy(), None).unwrap();
            let req = json!({
                "snapshot_version": ver.token(),
                "allow_lossy": true,
                "operations": [
                    { "op": "add", "type": "text", "at": [10.0, 20.0], "value": "PROBE", "height": 3.0 },
                    { "op": "add", "type": "mtext", "at": [10.0, 30.0], "value": "MPROBE", "height": 3.0, "width": 50.0 }
                ],
                "blocks": [
                    {
                        "name": "TAG_BLK",
                        "entities": [
                            { "type": "attdef", "tag": "NO", "at": [0.0, 0.0], "height": 2.5 }
                        ]
                    }
                ]
            });
            let res = edit_extended_with_cached(
                &src.to_string_lossy(),
                &req,
                &out.to_string_lossy(),
                &ProtectSpec::default(),
                Some((cached, ver)),
            )
            .unwrap();
            assert_eq!(res["ok"], true, "table_name={table_name} res={res}");
            let read_back = acadrust::DwgReader::from_file(&out).unwrap().read().unwrap();
            let mut saw_text = false;
            let mut saw_mtext = false;
            let mut saw_attdef = false;
            for e in read_back.entities() {
                match e {
                    EntityType::Text(t) => {
                        assert_eq!(t.style, table_name);
                        saw_text = true;
                    }
                    EntityType::MText(m) => {
                        assert_eq!(m.style, table_name);
                        saw_mtext = true;
                    }
                    EntityType::AttributeDefinition(a) => {
                        assert_eq!(a.text_style, table_name);
                        saw_attdef = true;
                    }
                    _ => {}
                }
            }
            assert!(saw_text && saw_mtext && saw_attdef);
        }
    }

    #[test]
    fn describe_entity_diff_names_text_style_mismatch() {
        let doc = CadDocument::new();
        let mut a = acadrust::Text::with_value("X", acadrust::Vector3::ZERO);
        a.style = "Standard".to_owned();
        let mut b = a.clone();
        b.style = "STANDARD".to_owned();
        let diff = describe_entity_diff(&doc, &doc, &EntityType::Text(Box::new(a)), &EntityType::Text(Box::new(b)));
        assert_eq!(diff.as_deref(), Some("text[style(Standard->STANDARD)]"));
    }

    /// AC1009 DWG with one Model line and one block `DOOR` that is inserted once.
    fn write_r12_source(path: &Path) -> Handle {
        use acadrust::entities::Insert;
        use acadrust::Line;
        let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1009);
        let line = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0)))
            .unwrap();
        let mut door = acadrust::tables::BlockRecord::new("DOOR");
        door.handle = doc.allocate_handle();
        let door_handle = door.handle;
        doc.block_records.add(door).unwrap();
        let mut leaf = Line::from_coords(0.0, 0.0, 0.0, 9.0, 0.0, 0.0);
        leaf.common.owner_handle = door_handle;
        doc.add_entity(EntityType::Line(leaf)).unwrap();
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("DOOR", acadrust::Vector3::ZERO))))
            .unwrap();
        acadrust::DwgWriter::write_to_file(path, &doc).unwrap();
        line
    }

    #[test]
    fn r12_dwg_edits_accept_regenerated_block_record_handles() {
        let mut failures = Vec::new();
        for op in ["add", "move"] {
            for mode in ["transaction", "strict", "lossy"] {
                let td = tempfile::tempdir().unwrap();
                let (src, out) = (td.path().join("r12.dwg"), td.path().join("out.dwg"));
                let line = write_r12_source(&src);
                let (src, out_str) = (src.to_string_lossy(), out.to_string_lossy());
                let (_, _, ver) = crate::doc_loader::load_versioned_doc(&src, None).unwrap();
                let operation = if op == "add" {
                    json!({ "op": "add", "type": "line", "from": [0.0, 50.0], "to": [100.0, 50.0] })
                } else {
                    json!({ "op": "move", "etype": "LINE", "handle_hex": format!("{:X}", line.value()), "delta": [0.0, 50.0] })
                };
                let mut req = json!({ "snapshot_version": ver.token(), "operations": [operation] });
                let res = if mode == "transaction" {
                    crate::drawing::edit(&src, &req, &out_str)
                } else {
                    req["allow_lossy"] = json!(mode == "lossy");
                    edit_extended(&src, &req, &out_str, &ProtectSpec::default())
                };
                if let Err(e) = res {
                    failures.push(format!("{op}/{mode}: {e}"));
                    continue;
                }
                let saved = acadrust::DwgReader::from_file(&out).unwrap().read().unwrap();
                assert_eq!(saved.version, acadrust::DxfVersion::AC1009);
                let model = saved.block_records.get("*Model_Space").unwrap().handle;
                assert!(saved.entities().any(|e| matches!(e, EntityType::Line(l)
                    if l.common.owner_handle == model && l.start.y == 50.0 && l.end.x == 100.0)));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    fn write_assoc_hatch_source(path: &Path) -> Handle {
        use acadrust::entities::{
            hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge},
            Hatch,
        };
        use acadrust::{Line, Vector2};
        let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1027);
        let pts = [(0., 0.), (100., 0.), (100., 100.), (0., 100.)];
        let mut lines = Vec::new();
        for i in 0..4 {
            let (x1, y1) = pts[i];
            let (x2, y2) = pts[(i + 1) % 4];
            let h = doc
                .add_entity(EntityType::Line(Line::from_coords(x1, y1, 0., x2, y2, 0.)))
                .unwrap();
            lines.push(h);
        }
        let mut hatch = Hatch::solid();
        hatch.is_associative = true;
        let mut bp = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        bp.flags.set_external(true);
        bp.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            pts.iter().map(|&(x, y)| Vector2::new(x, y)).collect(),
            true,
        )));
        bp.boundary_handles = lines.clone();
        hatch.add_path(bp);
        let hh = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
        for lh in &lines {
            doc.get_entity_mut(*lh).unwrap().common_mut().reactors.push(hh);
        }
        acadrust::DwgWriter::write_to_file(path, &doc).unwrap();
        lines[0]
    }

    #[test]
    fn cli_strict_flag_validates_aliases_before_applying_overrides() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("base.dxf");
        let out = td.path().join("copy.dxf");
        let line = json!({"type":"line","from":[0,0],"to":[10,0]});
        let created = crate::drawing::create(
            &json!({"units":"mm","entities":[line]}),
            &src.to_string_lossy(),
        ).unwrap();
        let run = |mut spec: Value, flag| {
            spec["snapshot_version"] = created["snapshot_version"].clone();
            spec["operations"] = json!([{"op":"add","type":"circle","center":[0,0],"radius":5}]);
            spec["dry_run"] = json!(true);
            spec["include_changes"] = json!(false);
            edit_extended_cli_compat(&src.to_string_lossy(), &spec, &out.to_string_lossy(), flag)
        };
        for (options, flag) in [
            (json!({}), true),
            (json!({"strict":true}), true),
            (json!({"strict_lossless":true}), false),
            (json!({"strict_lossless":true}), true),
        ] {
            let res = run(options, flag).unwrap();
            assert_eq!(res["readback_verified"], true);
            assert_eq!(res["published"], false);
            assert_eq!(res["entities"].as_array().unwrap().len(), 1);
            assert!(res.get("changes").is_none());
        }
        for invalid in [
            json!({"strict":"yes"}),
            json!({"strict_lossless":null}),
            json!({"strict":false,"strict_lossless":true}),
        ] {
            assert!(run(invalid, true).is_err());
        }
        assert!(!out.exists());
    }

    #[test]
    fn cli_strict_flag_overrides_an_explicit_false_for_destructive_fallback() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("assoc.dwg");
        let out = td.path().join("copy.dwg");
        let line = write_assoc_hatch_source(&src);
        let req = json!({
            "snapshot_version": crate::scene_ir::drawing_snapshot_version(&src).unwrap(),
            "operations": [{"op":"delete","etype":"LINE","handle_hex":format!("{:X}", line.value())}],
            "strict_lossless": false,
            "allow_lossy": true,
            "dry_run": true
        });
        let run = |flag| {
            edit_extended_cli_compat(&src.to_string_lossy(), &req, &out.to_string_lossy(), flag)
        };
        assert_eq!(run(false).unwrap()["degraded"], true);
        let refusal = run(true).unwrap_err().to_string();
        assert!(!refusal.contains("duplicate field"), "{refusal}");
        assert!(!out.exists());
    }

    #[test]
    fn default_non_strict_edit_detaches_assoc_hatch_and_strict_refuses() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("assoc.dwg");
        let out_ok = td.path().join("assoc_ok.dwg");
        let out_strict = td.path().join("assoc_strict.dwg");
        let line0 = write_assoc_hatch_source(&src);
        let (_, _, ver) = crate::doc_loader::load_versioned_doc(&src.to_string_lossy(), None).unwrap();
        let op = json!({ "op": "delete", "etype": "LINE", "handle_hex": format!("{:X}", line0.value()) });

        let req_strict = json!({ "snapshot_version": ver.token(), "strict": true, "operations": [op] });
        assert!(edit_extended(&src.to_string_lossy(), &req_strict, &out_strict.to_string_lossy(), &ProtectSpec::default()).is_err());
        assert!(!out_strict.exists());

        let req_default = json!({ "snapshot_version": ver.token(), "operations": [op] });
        let res = edit_extended(&src.to_string_lossy(), &req_default, &out_ok.to_string_lossy(), &ProtectSpec::default()).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["degraded"], true);
        assert!(res["degraded_reasons"].to_string().contains("association_detached_fallback(1)"), "{}", res["degraded_reasons"]);
        assert!(out_ok.exists());
    }
}
