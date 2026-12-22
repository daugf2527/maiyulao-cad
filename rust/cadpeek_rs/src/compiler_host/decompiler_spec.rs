//! Data/code-separated `DrawingSpec` export and overlay merge for large CAD drawings.
//!
//! Bypasses JS AST / 4 MiB source / 64 MiB VM heap limits by writing valid
//! `drawing::schema::Drawing` JSON straight between Rust and disk while leaving the
//! agent's JS script small, readable, and strictly sandboxed inside `workspace`.
//! Export streams model entities via `serde_json::Serializer` (`SerializeSeq`) without
//! buffering a model-entity `Vec<Value>` DOM; `load_and_merge_base_spec` reads a bounded
//! `<= 128 MiB` `base_spec` because `crate::drawing::create` currently takes `&Value`.

use super::decompiler::{
    collect_layout_entities, entity_type_label, normalize_polyline, quantize_for_fmt,
    sanitize_cad_name, sanitize_mtext_value, sanitize_single_line_text, MAX_EMITTED_BLOCKS,
    MAX_EMITTED_ENTITIES, MAX_EMITTED_LAYERS, MIN_WRITER_SCALE,
};
use crate::scene_ir::NormalizedScene;
use acadrust::{CadDocument, EntityType};
use serde::ser::{SerializeMap as _, SerializeSeq as _, Serializer};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read as _, Write as _};
use std::path::Path;

const MAX_SPEC_FILE_BYTES: u64 = 128 * 1024 * 1024;

struct SpecEmitCtx {
    layer_map: HashMap<String, String>,
    block_map: HashMap<String, String>,
    emitted_blocks: usize,
    emitted_block_entities: usize,
    emitted_entities: usize,
    skipped_count: usize,
    skipped_by_type: BTreeMap<String, usize>,
}

impl SpecEmitCtx {
    fn skip(&mut self, reason: &str) {
        *self.skipped_by_type.entry(reason.to_owned()).or_insert(0) += 1;
        self.skipped_count += 1;
    }

    fn safe_layer(&self, raw: &str) -> String {
        self.layer_map
            .get(&raw.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| "0".to_owned())
    }
}

fn build_spec_layers(doc: &CadDocument) -> (Vec<Value>, HashMap<String, String>) {
    let mut layers = Vec::new();
    let mut layer_map = HashMap::new();
    let mut used_lower = HashSet::new();
    used_lower.insert("0".to_owned());
    layer_map.insert("0".to_owned(), "0".to_owned());

    for ly in doc.layers.iter() {
        let key = ly.name.to_ascii_lowercase();
        if key == "0" {
            continue;
        }
        let raw_idx = ly.color.index().unwrap_or(7);
        let color = if (1..=255).contains(&raw_idx) {
            raw_idx as u8
        } else {
            7
        };
        if layers.len() < MAX_EMITTED_LAYERS {
            let safe = sanitize_cad_name(&ly.name, &mut used_lower, "LAYER");
            layer_map.insert(key, safe.clone());
            layers.push(json!({ "name": safe, "color": color }));
        } else {
            layer_map.insert(key, "0".to_owned());
        }
    }
    (layers, layer_map)
}

fn curve_to_spec(e: &EntityType, layer: &str) -> Result<Option<Value>, &'static str> {
    match e {
        EntityType::Line(l) => {
            let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                quantize_for_fmt(l.start.x),
                quantize_for_fmt(l.start.y),
                quantize_for_fmt(l.end.x),
                quantize_for_fmt(l.end.y),
            ) else {
                return Err("Line(degenerate)");
            };
            if x0 == x1 && y0 == y1 {
                return Err("Line(degenerate)");
            }
            Ok(Some(json!({
                "type": "line",
                "layer": layer,
                "from": [x0, y0],
                "to": [x1, y1],
            })))
        }
        EntityType::Circle(ci) => {
            let (Some(cx), Some(cy), Some(r)) = (
                quantize_for_fmt(ci.center.x),
                quantize_for_fmt(ci.center.y),
                quantize_for_fmt(ci.radius),
            ) else {
                return Err("Circle(degenerate)");
            };
            if r <= 0.0 {
                return Err("Circle(degenerate)");
            }
            Ok(Some(json!({
                "type": "circle",
                "layer": layer,
                "center": [cx, cy],
                "radius": r,
            })))
        }
        EntityType::Arc(ar) => {
            let (Some(cx), Some(cy), Some(r)) = (
                quantize_for_fmt(ar.center.x),
                quantize_for_fmt(ar.center.y),
                quantize_for_fmt(ar.radius),
            ) else {
                return Err("Arc(degenerate)");
            };
            if r <= 0.0 || !ar.start_angle.is_finite() || !ar.end_angle.is_finite() {
                return Err("Arc(degenerate)");
            }
            let (Some(sdeg), Some(edeg)) = (
                quantize_for_fmt(ar.start_angle.to_degrees()),
                quantize_for_fmt(ar.end_angle.to_degrees()),
            ) else {
                return Err("Arc(degenerate)");
            };
            if (edeg - sdeg).rem_euclid(360.0) <= 1e-6 {
                return Err("Arc(degenerate)");
            }
            Ok(Some(json!({
                "type": "arc",
                "layer": layer,
                "center": [cx, cy],
                "radius": r,
                "start_deg": sdeg,
                "end_deg": edeg,
            })))
        }
        EntityType::LwPolyline(lp) => {
            let pts: Vec<[f64; 2]> = lp
                .vertices
                .iter()
                .map(|v| [v.location.x, v.location.y])
                .collect();
            let bulges: Vec<f64> = lp.vertices.iter().map(|v| v.bulge).collect();
            let Some((npts, nbulges, closed)) = normalize_polyline(&pts, &bulges, lp.is_closed)
            else {
                return Err("LwPolyline(degenerate)");
            };
            let mut v = json!({
                "type": "polyline",
                "layer": layer,
                "points": npts,
                "closed": closed,
            });
            if nbulges.iter().any(|b| b.abs() > 1e-12) {
                v["bulges"] = json!(nbulges);
            }
            Ok(Some(v))
        }
        _ => Ok(None),
    }
}

fn text_to_spec(e: &EntityType, layer: &str) -> Result<Option<Value>, &'static str> {
    match e {
        EntityType::Text(t) => {
            let (x, y) = crate::text_anchor_ocs(t);
            let (Some(qx), Some(qy), Some(qh)) = (
                quantize_for_fmt(x),
                quantize_for_fmt(y),
                quantize_for_fmt(t.height),
            ) else {
                return Err("Text(invalid)");
            };
            if qh <= 0.0 {
                return Err("Text(invalid)");
            }
            let Some(clean) = sanitize_single_line_text(&t.value) else {
                return Err("Text(invalid_value)");
            };
            let rot = if t.rotation.is_finite() {
                quantize_for_fmt(t.rotation.to_degrees()).unwrap_or(0.0)
            } else {
                0.0
            };
            Ok(Some(json!({
                "type": "text",
                "layer": layer,
                "at": [qx, qy],
                "value": clean,
                "height": qh,
                "rotation_deg": rot,
            })))
        }
        EntityType::MText(m) => {
            let (Some(qx), Some(qy), Some(qh)) = (
                quantize_for_fmt(m.insertion_point.x),
                quantize_for_fmt(m.insertion_point.y),
                quantize_for_fmt(m.height),
            ) else {
                return Err("MText(invalid)");
            };
            if qh <= 0.0 {
                return Err("MText(invalid)");
            }
            let Some(clean) = sanitize_mtext_value(&m.value) else {
                return Err("MText(invalid_value)");
            };
            let w = if m.rectangle_width.is_finite() && m.rectangle_width > 0.0 {
                quantize_for_fmt(m.rectangle_width).unwrap_or(0.0)
            } else {
                0.0
            };
            Ok(Some(json!({
                "type": "mtext",
                "layer": layer,
                "at": [qx, qy],
                "value": clean,
                "height": qh,
                "width": w,
            })))
        }
        _ => Ok(None),
    }
}

fn dim_to_spec(d: &acadrust::entities::Dimension, layer: &str) -> Option<Value> {
    match d {
        acadrust::entities::Dimension::Linear(dl) => {
            let rot_deg = dl.rotation.to_degrees().rem_euclid(360.0);
            let theta = if rot_deg > 0.0 && rot_deg < 360.0 {
                rot_deg.to_radians()
            } else {
                0.0
            };
            let (ux, uy) = (theta.cos(), theta.sin());
            let (dx, dy) = (
                dl.second_point.x - dl.first_point.x,
                dl.second_point.y - dl.first_point.y,
            );
            let span = dx.hypot(dy);
            let proj = dx * ux + dy * uy;
            let (nx, ny) = (-uy, ux);
            let sep = (dl.definition_point.x - dl.second_point.x) * nx
                + (dl.definition_point.y - dl.second_point.y) * ny;
            if !span.is_finite()
                || !proj.is_finite()
                || proj.abs() <= 1e-6 * span.max(1.0)
                || !sep.is_finite()
                || sep.abs() <= 1e-6
            {
                return None;
            }
            Some(json!({
                "type": "dimension",
                "mode": "linear",
                "layer": layer,
                "from": [dl.first_point.x, dl.first_point.y],
                "to": [dl.second_point.x, dl.second_point.y],
                "rotation_deg": rot_deg,
                "dim_line_point": [dl.definition_point.x, dl.definition_point.y],
            }))
        }
        acadrust::entities::Dimension::Aligned(da) => {
            let (dx, dy) = (
                da.second_point.x - da.first_point.x,
                da.second_point.y - da.first_point.y,
            );
            let len = dx.hypot(dy);
            if !len.is_finite() || len <= 1e-9 {
                return None;
            }
            let (ux, uy) = (dx / len, dy / len);
            let (px, py) = (
                da.definition_point.x - da.second_point.x,
                da.definition_point.y - da.second_point.y,
            );
            let perp = (px - (px * ux + py * uy) * ux).hypot(py - (px * ux + py * uy) * uy);
            if !perp.is_finite() || perp <= 1e-6 {
                return None;
            }
            Some(json!({
                "type": "dimension",
                "mode": "aligned",
                "layer": layer,
                "from": [da.first_point.x, da.first_point.y],
                "to": [da.second_point.x, da.second_point.y],
                "dim_line_point": [da.definition_point.x, da.definition_point.y],
            }))
        }
        acadrust::entities::Dimension::Radius(dr) => {
            let (c, p) = (dr.angle_vertex, dr.definition_point);
            if (p.x - c.x).hypot(p.y - c.y) <= 1e-9 {
                return None;
            }
            Some(json!({
                "type": "dimension",
                "mode": "radius",
                "layer": layer,
                "from": [c.x, c.y],
                "to": [p.x, p.y],
                "offset": dr.leader_length.max(0.0),
            }))
        }
        acadrust::entities::Dimension::Diameter(dd) => {
            let (c, p) = (dd.center(), dd.angle_vertex);
            if (p.x - c.x).hypot(p.y - c.y) <= 1e-9 {
                return None;
            }
            Some(json!({
                "type": "dimension",
                "mode": "diameter",
                "layer": layer,
                "from": [c.x, c.y],
                "to": [p.x, p.y],
                "offset": dd.leader_length.max(0.0),
            }))
        }
        _ => None,
    }
}

fn build_spec_blocks(
    doc: &CadDocument,
    entities: &[&EntityType],
    ctx: &mut SpecEmitCtx,
) -> Vec<Value> {
    let mut referenced = HashSet::new();
    for e in entities {
        if let Some(ins) = cad_kernel::as_insert(e) {
            referenced.insert(ins.block_name.to_ascii_lowercase());
        }
    }
    let mut blocks = Vec::new();
    let mut used_lower = HashSet::new();
    for br in doc.block_records.iter() {
        if br.is_model_space() || br.is_paper_space() || br.entity_handles.is_empty() {
            continue;
        }
        let key = br.name.to_ascii_lowercase();
        if !referenced.contains(&key) || ctx.emitted_blocks >= MAX_EMITTED_BLOCKS {
            continue;
        }
        let mut blk_ents = Vec::new();
        for &h in &br.entity_handles {
            let Some(ent) = doc.get_entity(h) else {
                continue;
            };
            let layer = ctx.safe_layer(&ent.common().layer);
            if let Ok(Some(v)) = curve_to_spec(ent, &layer) {
                blk_ents.push(v);
            } else if let Ok(Some(v)) = text_to_spec(ent, &layer) {
                blk_ents.push(v);
            }
        }
        if blk_ents.is_empty() {
            continue;
        }
        if ctx.emitted_block_entities.saturating_add(blk_ents.len()) > MAX_EMITTED_ENTITIES {
            ctx.skip("BlockEntityBudgetCap");
            continue;
        }
        let safe = sanitize_cad_name(&br.name, &mut used_lower, "BLK");
        ctx.block_map.insert(key, safe.clone());
        ctx.emitted_block_entities += blk_ents.len();
        ctx.emitted_blocks += 1;
        blocks.push(json!({ "name": safe, "entities": blk_ents }));
    }
    blocks
}

fn convert_entity_to_spec(e: &EntityType, ctx: &mut SpecEmitCtx) -> Option<Value> {
    let layer = ctx.safe_layer(&e.common().layer);
    match curve_to_spec(e, &layer) {
        Ok(Some(v)) => return Some(v),
        Ok(None) => {}
        Err(reason) => {
            ctx.skip(reason);
            return None;
        }
    }
    match text_to_spec(e, &layer) {
        Ok(Some(v)) => return Some(v),
        Ok(None) => {}
        Err(reason) => {
            ctx.skip(reason);
            return None;
        }
    }
    if let EntityType::Dimension(d) = e {
        if let Some(v) = dim_to_spec(d, &layer) {
            return Some(v);
        }
        ctx.skip(&format!("Dimension({d:?})").split(',').next().unwrap_or("Dimension"));
        return None;
    }
    if let Some(ins) = cad_kernel::as_insert(e) {
        let Some(safe_blk) = ctx.block_map.get(&ins.block_name.to_ascii_lowercase()) else {
            ctx.skip("Insert(unresolved_block)");
            return None;
        };
        let (sx, sy) = (ins.x_scale(), ins.y_scale());
        if !sx.is_finite()
            || !sy.is_finite()
            || sx.abs() < MIN_WRITER_SCALE
            || sy.abs() < MIN_WRITER_SCALE
            || !ins.insert_point.x.is_finite()
            || !ins.insert_point.y.is_finite()
        {
            ctx.skip("Insert(invalid_transform)");
            return None;
        }
        let rot = if ins.rotation.is_finite() {
            quantize_for_fmt(ins.rotation.to_degrees()).unwrap_or(0.0)
        } else {
            0.0
        };
        return Some(json!({
            "type": "insert",
            "layer": layer,
            "block": safe_blk,
            "at": [ins.insert_point.x, ins.insert_point.y],
            "rotation_deg": rot,
            "scale_x": sx,
            "scale_y": sy,
        }));
    }
    ctx.skip(&entity_type_label(e));
    None
}

struct EntityStream<'a> {
    visible: &'a [&'a EntityType],
    ctx: RefCell<&'a mut SpecEmitCtx>,
}

impl Serialize for EntityStream<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        let mut ctx = self.ctx.borrow_mut();
        for &e in self.visible {
            if ctx.emitted_block_entities.saturating_add(ctx.emitted_entities)
                >= MAX_EMITTED_ENTITIES
            {
                ctx.skip("EntityBudgetCap");
                continue;
            }
            if let Some(v) = convert_entity_to_spec(e, &mut ctx) {
                seq.serialize_element(&v)?;
                ctx.emitted_entities += 1;
            }
        }
        serde::ser::SerializeSeq::end(seq)
    }
}

/// Export the active layout directly to a `drawing::schema::Drawing`-compatible JSON file
/// inside `workspace`, streaming model entities without allocating JS AST/heap entities.
pub(super) fn export_drawing_spec_file(
    doc: &CadDocument,
    scene: &NormalizedScene,
    snapshot_version: &str,
    out_path: &Path,
    include_hidden: bool,
) -> Result<Value, String> {
    let parent = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let units = super::construction_ir::normalize_ir_units(&scene.units.name);
    let (layers, layer_map) = build_spec_layers(doc);
    let visible: Vec<&EntityType> = collect_layout_entities(doc, &scene.active_layout)
        .into_iter()
        .filter(|e| {
            let c = e.common();
            !c.invisible && (include_hidden || !scene.is_layer_hidden(&c.layer))
        })
        .collect();
    let mut ctx = SpecEmitCtx {
        layer_map,
        block_map: HashMap::new(),
        emitted_blocks: 0,
        emitted_block_entities: 0,
        emitted_entities: 0,
        skipped_count: 0,
        skipped_by_type: BTreeMap::new(),
    };
    let blocks = build_spec_blocks(doc, &visible, &mut ctx);
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("exportSpec temp file failed: {e}"))?;
    {
        let mut writer = BufWriter::new(tmp.as_file_mut());
        let mut ser = serde_json::Serializer::new(&mut writer);
        let mut map = ser
            .serialize_map(Some(4))
            .map_err(|e| format!("exportSpec serialize failed: {e}"))?;
        map.serialize_entry("units", &units)
            .map_err(|e| format!("exportSpec serialize failed: {e}"))?;
        map.serialize_entry("layers", &layers)
            .map_err(|e| format!("exportSpec serialize failed: {e}"))?;
        map.serialize_entry("blocks", &blocks)
            .map_err(|e| format!("exportSpec serialize failed: {e}"))?;
        map.serialize_entry(
            "entities",
            &EntityStream {
                visible: &visible,
                ctx: RefCell::new(&mut ctx),
            },
        )
        .map_err(|e| format!("exportSpec serialize failed: {e}"))?;
        serde::ser::SerializeMap::end(map)
            .map_err(|e| format!("exportSpec serialize failed: {e}"))?;
        writer
            .flush()
            .map_err(|e| format!("exportSpec flush failed: {e}"))?;
    }
    let bytes = tmp.as_file().metadata().map(|m| m.len()).unwrap_or(0);
    tmp.persist(out_path)
        .map_err(|e| format!("exportSpec persist failed: {}", e.error))?;
    let total_entities = ctx.emitted_entities.saturating_add(ctx.emitted_block_entities);

    Ok(json!({
        "ok": true,
        "path": out_path.to_string_lossy(),
        "snapshot_version": snapshot_version,
        "layout": scene.active_layout,
        "units": units,
        "layer_count": layers.len(),
        "block_count": ctx.emitted_blocks,
        "block_entity_count": ctx.emitted_block_entities,
        "entity_count": ctx.emitted_entities,
        "total_entity_count": total_entities,
        "bytes": bytes,
        "loss_report": {
            "lossy": ctx.skipped_count > 0,
            "replayable": ctx.emitted_entities > 0 && total_entities <= MAX_EMITTED_ENTITIES,
            "emitted_entity_count": ctx.emitted_entities,
            "emitted_block_count": ctx.emitted_blocks,
            "emitted_block_entity_count": ctx.emitted_block_entities,
            "skipped_count": ctx.skipped_count,
            "skipped_by_type": ctx.skipped_by_type,
        },
    }))
}

fn merge_named_array(base: &mut Vec<Value>, overlay: &[Value], case_insensitive: bool) {
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    for (i, item) in base.iter().enumerate() {
        if let Some(name) = item.get("name").and_then(Value::as_str) {
            let key = if case_insensitive {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            index_by_name.insert(key, i);
        }
    }
    for item in overlay {
        if let Some(name) = item.get("name").and_then(Value::as_str) {
            let key = if case_insensitive {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            if let Some(&idx) = index_by_name.get(&key) {
                base[idx] = item.clone();
                continue;
            }
            index_by_name.insert(key, base.len());
        }
        base.push(item.clone());
    }
}

fn read_bounded_spec_value(
    reader: impl std::io::Read,
    max_bytes: u64,
    label: &str,
) -> Result<Value, String> {
    let mut buf = Vec::new();
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("base_spec read failed ({label}): {e}"))?;
    if (buf.len() as u64) > max_bytes {
        return Err(format!(
            "base_spec exceeds {} bytes (read > {} bytes)",
            max_bytes, max_bytes
        ));
    }
    serde_json::from_slice(&buf).map_err(|e| format!("base_spec parse failed ({label}): {e}"))
}

/// Read a workspace-validated `base_spec` JSON file and merge any overlay fields from `overlay`
/// on top (stripping `"base_spec"` before passing to `crate::drawing::create`).
pub(super) fn load_and_merge_base_spec(base_path: &Path, overlay: &Value) -> Result<Value, String> {
    let file = File::open(base_path)
        .map_err(|e| format!("base_spec open failed ({}): {e}", base_path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("base_spec stat failed ({}): {e}", base_path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "base_spec must be a regular file ({})",
            base_path.display()
        ));
    }
    if meta.len() > MAX_SPEC_FILE_BYTES {
        return Err(format!(
            "base_spec exceeds {} bytes ({} bytes)",
            MAX_SPEC_FILE_BYTES,
            meta.len()
        ));
    }
    let mut base_val = read_bounded_spec_value(
        BufReader::new(file),
        MAX_SPEC_FILE_BYTES,
        &base_path.display().to_string(),
    )?;
    let Some(base_obj) = base_val.as_object_mut() else {
        return Err("base_spec must be a JSON object".to_owned());
    };
    let Some(ov_obj) = overlay.as_object() else {
        return Err("drawing spec must be a JSON object".to_owned());
    };
    merge_spec_objects(base_obj, ov_obj)?;
    Ok(base_val)
}

fn count_spec_array_len(obj: &Map<String, Value>, key: &str) -> usize {
    obj.get(key)
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

fn count_block_entities(obj: &Map<String, Value>) -> usize {
    obj.get("blocks")
        .and_then(Value::as_array)
        .map_or(0, |blocks| {
            blocks
                .iter()
                .filter_map(|b| b.get("entities").and_then(Value::as_array))
                .fold(0usize, |acc, arr| acc.saturating_add(arr.len()))
        })
}

fn merge_spec_objects(
    base_obj: &mut Map<String, Value>,
    ov_obj: &Map<String, Value>,
) -> Result<(), String> {
    if let Some(u) = ov_obj.get("units").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        base_obj.insert("units".to_owned(), Value::String(u.to_owned()));
    }
    for (key, case_insensitive) in [
        ("layers", true),
        ("blocks", true),
        ("linetypes", true),
        ("dimension_styles", true),
        ("text_styles", true),
        ("layouts", false),
    ] {
        if let Some(ov_arr) = ov_obj.get(key).and_then(Value::as_array) {
            if ov_arr.is_empty() {
                continue;
            }
            let base_arr = base_obj
                .entry(key.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| format!("base_spec.{key} must be an array"))?;
            merge_named_array(base_arr, ov_arr, case_insensitive);
        }
    }
    for key in ["entities", "operations"] {
        if let Some(ov_arr) = ov_obj.get(key).and_then(Value::as_array) {
            if ov_arr.is_empty() {
                continue;
            }
            let base_arr = base_obj
                .entry(key.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| format!("base_spec.{key} must be an array"))?;
            base_arr.extend(ov_arr.iter().cloned());
        }
    }
    let layer_cnt = count_spec_array_len(base_obj, "layers");
    let block_cnt = count_spec_array_len(base_obj, "blocks");
    if layer_cnt > MAX_EMITTED_LAYERS || block_cnt > MAX_EMITTED_BLOCKS {
        return Err(format!(
            "merged drawing exceeds table cap (layers={layer_cnt}/{MAX_EMITTED_LAYERS}, blocks={block_cnt}/{MAX_EMITTED_BLOCKS})"
        ));
    }
    let model_cnt = count_spec_array_len(base_obj, "entities");
    let op_cnt = count_spec_array_len(base_obj, "operations");
    let block_ent_cnt = count_block_entities(base_obj);
    let total_cnt = model_cnt.saturating_add(op_cnt).saturating_add(block_ent_cnt);
    if total_cnt > MAX_EMITTED_ENTITIES {
        return Err(format!(
            "merged drawing exceeds {MAX_EMITTED_ENTITIES} total entities (model={model_cnt} + ops={op_cnt} + block_entities={block_ent_cnt} = {total_cnt})"
        ));
    }
    for (k, v) in ov_obj {
        if matches!(
            k.as_str(),
            "base_spec"
                | "units"
                | "layers"
                | "blocks"
                | "entities"
                | "operations"
                | "linetypes"
                | "dimension_styles"
                | "text_styles"
                | "layouts"
        ) {
            continue;
        }
        base_obj.insert(k.clone(), v.clone());
    }
    base_obj.remove("base_spec");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{export_drawing_spec_file, load_and_merge_base_spec};
    use acadrust::entities::{Circle, Line};
    use acadrust::tables::Layer;
    use acadrust::{CadDocument, EntityType};
    use serde_json::json;

    #[test]
    fn export_spec_and_merge_overlay_round_trips_through_drawing_create() {
        let mut doc = CadDocument::new();
        let _ = doc.layers.add(Layer::new("WALL"));
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
        line.common.layer = "WALL".to_owned();
        doc.add_entity(EntityType::Line(line)).unwrap();
        let circle = Circle::from_center_radius(acadrust::Vector3::new(50.0, 50.0, 0.0), 10.0);
        doc.add_entity(EntityType::Circle(circle)).unwrap();

        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .expect("scene");
        let td = tempfile::tempdir().unwrap();
        let spec_path = td.path().join("base.spec.json");
        let summary = export_drawing_spec_file(&doc, &scene, "v1", &spec_path, false).unwrap();
        assert_eq!(summary["ok"], true);
        assert_eq!(summary["entity_count"], 2);

        let overlay = json!({
            "base_spec": "base.spec.json",
            "units": "mm",
            "layers": [{ "name": "NEW", "color": 1 }],
            "entities": [{ "type": "line", "layer": "NEW", "from": [0.0, 10.0], "to": [10.0, 10.0] }],
        });
        let merged = load_and_merge_base_spec(&spec_path, &overlay).unwrap();
        let out_dxf = td.path().join("merged.dxf");
        let created = crate::drawing::create(&merged, &out_dxf.to_string_lossy()).unwrap();
        assert_eq!(created["ok"], true);
        assert_eq!(created["entities_created"], 3);
        assert_eq!(created["readback_verified"], true);
    }

    #[test]
    fn merge_spec_counts_block_entities_against_total_entity_cap() {
        let cap = super::MAX_EMITTED_ENTITIES;
        let mut base = json!({
            "units": "mm",
            "blocks": [{ "name": "B", "entities": vec![serde_json::Value::Null; cap] }],
            "entities": [],
        });
        let overlay = json!({
            "base_spec": "base.spec.json",
            "entities": [{ "type": "line", "from": [0.0, 0.0], "to": [1.0, 0.0] }],
        });
        let err = super::merge_spec_objects(
            base.as_object_mut().unwrap(),
            overlay.as_object().unwrap(),
        )
        .unwrap_err();
        assert!(
            err.contains(&format!("block_entities={cap}")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn read_bounded_spec_value_rejects_streams_past_limit() {
        let ok = super::read_bounded_spec_value(std::io::Cursor::new(b"{}"), 2, "mem").unwrap();
        assert_eq!(ok, json!({}));
        let err =
            super::read_bounded_spec_value(std::io::Cursor::new(b"{\"a\":1}"), 4, "mem").unwrap_err();
        assert!(err.contains("exceeds 4 bytes"), "unexpected error: {err}");
    }
}
