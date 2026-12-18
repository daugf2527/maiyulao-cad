//! Unified v7/v11.1 Workspace Bridge (`v7_bridge.rs`).
//!
//! Keeps core kernel modules (`lib.rs`, `scene_ir.rs`, `rich_ir/`, `topology.rs`,
//! `batch_frames.rs`, `protocol.rs`) strictly domain-agnostic while cleanly wiring:
//! - `cad_plugin_api`: `.maiyulao-context.toml` auto-discovery/persistence, `RulePack`,
//!   `SceneSummaryView`, and non-blocking epistemic `elicitation` envelopes.
//! - `cad_enablers`: dynamic blocks/BOM variants, evaluated DIESEL/ACAD fields,
//!   vertical AEC/Civil3D/Map3D classes, annotative scales, DB integrity audit,
//!   and smart block duplicate anomaly detection.
//! - `cad_standards`: `.dws`/`.dwt`/`.toml` standards compliance, `.dst` sheet sets,
//!   and `.las` layer-state validation.
//! - `cad_sidecar`: multi-sheet `ProjectGraph` contradiction/dangling-callout detection,
//!   exploded stroke-text detection, and read-only step-budgeted AutoLISP probe.

use acadrust::{CadDocument, EntityType};
use cad_enablers::{
    decode_document_custom_entities, default_enabler_registry, document_anno_all_visible,
    document_annotation_scale, evaluate_document_fields, extract_all_dynamic_blocks,
    extract_document_upstream_metadata, extract_underlays_and_gis, group_dynamic_bom_variants,
    inspect_vertical_classes, list_document_scales, run_db_integrity_audit, run_smart_block_count,
    run_smart_block_count_in_area,
};
use cad_plugin_api::{
    diagnose_scene_ambiguities_with_pack, discover_context_for_drawing,
    save_or_merge_context_toml, AnonymousBlockStat, CalibratedDimStats,
    ElicitationEnvelope, FrameSummaryBrief, GapHistogramBucket, RulePack, SceneSummaryView,
    VerbKind, ZeroLayerStyleCluster,
};
use cad_sidecar::{
    build_accore_invocation, detect_exploded_stroke_text, eval_autolisp,
    execute_accore_invocation, validate_plugin_path, AccoreBridgeConfig, ProjectGraph,
    StrokeOcrConfig, StrokeOcrSidecarClient,
};
use cad_standards::{
    check_document_against_standards_with_metrics, extract_document_layer_states,
    import_las_into_document, load_standards_from_file, load_standards_from_toml_file,
    read_dst_database, read_dst_file, read_las_file, validate_document_against_layer_state,
};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

thread_local! {
    static ACTIVE_RULE_PACK: RefCell<Option<RulePack>> = const { RefCell::new(None) };
}

pub struct ActiveRulePackGuard {
    prev: Option<RulePack>,
}

impl Drop for ActiveRulePackGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        let _ = ACTIVE_RULE_PACK.try_with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

/// Enter an RAII thread-local [`RulePack`] scope. Restores previous pack on drop.
#[must_use]
pub fn enter_active_rule_pack(pack: &RulePack) -> ActiveRulePackGuard {
    enter_rule_pack_snapshot(Some(pack))
}

/// A stolen Rayon job may run inside a different request. An absent pack must
/// temporarily clear that request's pack, too.
#[must_use]
pub(crate) fn enter_rule_pack_snapshot(pack: Option<&RulePack>) -> ActiveRulePackGuard {
    let prev = ACTIVE_RULE_PACK.replace(pack.cloned());
    ActiveRulePackGuard { prev }
}

/// Snapshot the current thread-local [`RulePack`] so Rayon workers can inherit parent context.
pub fn snapshot_active_rule_pack() -> Option<RulePack> {
    ACTIVE_RULE_PACK.with(|slot| slot.borrow().clone())
}

/// Enter an optional thread-local [`RulePack`] scope (used by worker threads inheriting parent TLS).
#[must_use]
pub fn enter_active_rule_pack_opt(pack: Option<&RulePack>) -> Option<ActiveRulePackGuard> {
    pack.map(enter_active_rule_pack)
}

/// Scope an active [`RulePack`] on the current thread so downstream domain modules
/// (`domains/titleblock.rs`, `domains/aec_rooms.rs`, `domains/aec.rs`) consume
/// `[titleblock_aliases]` and `[semantic_layers]` without mutating kernel signatures.
pub fn with_active_rule_pack<R, F: FnOnce() -> R>(pack: &RulePack, f: F) -> R {
    let _guard = enter_active_rule_pack(pack);
    f()
}

/// Snapshot the currently active thread-local [`cad_plugin_api::ProjectContext`] if any
/// `--context` or `.maiyulao-context.toml` rule pack is in scope.
pub fn active_project_context() -> Option<cad_plugin_api::ProjectContext> {
    ACTIVE_RULE_PACK.with(|slot| slot.borrow().as_ref().map(|p| p.context.clone()))
}

/// Use confirmed project units first without copying the project's rule maps.
pub(crate) fn model_unit_mm(insunits: i16) -> Option<f64> {
    ACTIVE_RULE_PACK.with(|slot| {
        slot.borrow().as_ref()
            .and_then(|p| p.context.unit_conversion())
            .map(|u| u.len_to_m * 1000.)
            .or_else(|| crate::DrawingScaleContext::insunits_scale_to_mm(insunits))
    })
}

/// Evaluate active `[semantic_layers]` rules against an entity's raw layer + visual style.
pub fn resolve_active_semantic_layer(
    raw_layer: &str,
    aci_color: Option<i16>,
    lineweight_mm: Option<f64>,
    linetype: Option<&str>,
    block_name: Option<&str>,
) -> Option<String> {
    ACTIVE_RULE_PACK.with(|slot| {
        let borrow = slot.borrow();
        let pack = borrow.as_ref()?;
        if pack.semantic_layers.is_empty() {
            return None;
        }
        pack.resolve_virtual_semantic_layer_with_block(
            raw_layer,
            aci_color,
            lineweight_mm,
            linetype,
            block_name,
        )
        .map(str::to_string)
    })
}

fn canonical_tb_key_from_slot(slot_name: &str) -> Option<(&'static str, bool)> {
    match slot_name.trim().to_ascii_lowercase().as_str() {
        "drawing_title" | "title" => Some(("DRAWING TITLE", false)),
        "drawing_no" | "dwg_no" | "doc_no" => Some(("DRAWING NO", false)),
        "scale" => Some(("SCALE", false)),
        "date" | "issue_date" => Some(("DATE", true)),
        "project" | "project_name" => Some(("PROJECT", false)),
        "company" | "firm" | "design_institute" => Some(("COMPANY", false)),
        "author" | "drawn" | "designed" => Some(("DRAWN", false)),
        "revision" | "rev" => Some(("REVISION", false)),
        "sheet" | "sheet_no" => Some(("SHEET", false)),
        _ => None,
    }
}

/// Match a normalized uppercase title-block label against active `[titleblock_aliases]`
/// from `.maiyulao-context.toml` / `--context`.
pub fn match_active_titleblock_alias(norm_upper: &str) -> Option<(&'static str, bool)> {
    let compact: String = norm_upper
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '：' | ';' | '；' | '.'))
        .collect();
    if compact.is_empty() {
        return None;
    }
    ACTIVE_RULE_PACK.with(|slot| {
        let borrow = slot.borrow();
        let pack = borrow.as_ref()?;
        if pack.titleblock_aliases.is_empty() {
            return None;
        }
        for (slot_key, aliases) in &pack.titleblock_aliases {
            let Some(canon) = canonical_tb_key_from_slot(slot_key) else {
                continue;
            };
            for alias in aliases {
                let alias_norm: String = alias
                    .trim()
                    .trim_end_matches([':', '：', ';', '；', '.'])
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_uppercase();
                let alias_compact: String = alias_norm
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if (!alias_norm.is_empty() && norm_upper == alias_norm)
                    || (!alias_compact.is_empty() && compact == alias_compact)
                {
                    return Some(canon);
                }
            }
        }
        None
    })
}

/// Read-only resolution of effective [`RulePack`] (discovers `.maiyulao-context.toml` and
/// merges optional `--context` without writing anything to disk). Call [`persist_rule_pack_context`]
/// only after argument validation and command execution succeed.
pub fn resolve_rule_pack_readonly(
    target_path: &Path,
    context_arg: Option<&str>,
) -> Result<(Option<PathBuf>, RulePack), String> {
    let (mut source_file, mut pack) = match discover_context_for_drawing(target_path)? {
        Some((p, discovered)) => (Some(p), discovered),
        None => (None, RulePack::default()),
    };

    if let Some(raw) = context_arg.map(str::trim).filter(|s| !s.is_empty()) {
        let overlay = if raw.starts_with('{') {
            RulePack::from_json_str(raw)?
        } else {
            let p = Path::new(raw);
            if !p.exists() {
                return Err(format!(
                    "InvalidArgs: context file '{}' does not exist (pass inline JSON '{{...}}' or an existing .toml/.json path)",
                    p.display()
                ));
            }
            if source_file.is_none() {
                source_file = Some(p.to_path_buf());
            }
            RulePack::from_file(p)?
        };
        merge_rule_pack(&mut pack, &overlay);
    }

    Ok((source_file, pack))
}

/// Atomically merge & persist `pack.context` into `<target_dir>/.maiyulao-context.toml`.
pub fn persist_rule_pack_context(target_path: &Path, pack: &RulePack) -> Result<PathBuf, String> {
    let target_dir = if target_path.is_dir() {
        target_path
    } else {
        target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    };
    save_or_merge_context_toml(target_dir, &pack.context)
}

/// Persist `pack.context` only after a command has succeeded, and patch `source_file`
/// inside any `context_applied` payload (both top-level and `inspect.context_applied`)
/// so the returned JSON accurately reflects the written `.maiyulao-context.toml`.
pub fn finalize_saved_context_in_json(
    target_path: &Path,
    pack: &RulePack,
    save_context: bool,
    val: Option<&mut Value>,
) -> Result<Option<PathBuf>, String> {
    if !save_context {
        return Ok(None);
    }
    let saved = persist_rule_pack_context(target_path, pack)?;
    let saved_str = saved.display().to_string();
    if let Some(root) = val {
        let patch_ctx = |obj: &mut Map<String, Value>| {
            if let Some(ca) = obj.get_mut("context_applied").and_then(|v| v.as_object_mut()) {
                ca.insert("source_file".into(), json!(saved_str));
            }
        };
        if let Some(top_obj) = root.as_object_mut() {
            patch_ctx(top_obj);
            if let Some(ins_obj) = top_obj.get_mut("inspect").and_then(|v| v.as_object_mut()) {
                patch_ctx(ins_obj);
            }
        }
    }
    Ok(Some(saved))
}

/// Resolve effective [`RulePack`] for a target drawing or directory:
/// 1. Auto-discover `<dir>/.maiyulao-context.toml` walking upward via `discover_context_for_drawing`.
/// 2. If `context_arg` is provided, parse inline JSON (`{...}`) or `.toml`/`.json` file path and merge.
/// 3. If `save_context == true`, atomically merge & persist `pack.context` into `<target_dir>/.maiyulao-context.toml`.
pub fn resolve_rule_pack(
    target_path: &Path,
    context_arg: Option<&str>,
    save_context: bool,
) -> Result<(Option<PathBuf>, RulePack), String> {
    let (mut source_file, pack) = resolve_rule_pack_readonly(target_path, context_arg)?;
    if save_context {
        source_file = Some(persist_rule_pack_context(target_path, &pack)?);
    }
    Ok((source_file, pack))
}

fn merge_rule_pack(base: &mut RulePack, overlay: &RulePack) {
    if overlay.meta.pack_name.is_some() {
        base.meta.pack_name = overlay.meta.pack_name.clone();
    }
    if overlay.meta.version.is_some() {
        base.meta.version = overlay.meta.version.clone();
    }
    if overlay.meta.inherits_dws.is_some() {
        base.meta.inherits_dws = overlay.meta.inherits_dws.clone();
    }
    if overlay.meta.description.is_some() {
        base.meta.description = overlay.meta.description.clone();
    }
    base.context.merge_from(&overlay.context);
    for (k, v) in &overlay.semantic_layers {
        base.semantic_layers.insert(k.clone(), v.clone());
    }
    for (k, v) in &overlay.titleblock_aliases {
        base.titleblock_aliases.insert(k.clone(), v.clone());
    }
    if !overlay.compliance_rules.is_empty() {
        base.compliance_rules = overlay.compliance_rules.clone();
    }
}

/// Extract an optional `--context`-equivalent string from MCP tool arguments where
/// `"context"` may be either a JSON object or a string (inline JSON or file path).
pub fn extract_mcp_context_arg(args: &Value) -> Result<Option<String>, String> {
    match args.get("context") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(Value::Object(_)) => serde_json::to_string(&args["context"])
            .map(Some)
            .map_err(|e| format!("InvalidArgs: failed serializing MCP context object: {e}")),
        Some(_) => Err("InvalidArgs: 'context' must be a JSON object or path string".to_string()),
    }
}

/// Build a compact `"context_applied"` JSON object whenever `pack.context` is non-empty,
/// explicitly distinguishing runtime-consumed `effective_fields` from persisted-only
/// `saved_only_fields` so callers are never misled about which context keys affect computation.
pub fn build_context_applied_json(source_file: Option<&Path>, pack: &RulePack) -> Option<Value> {
    if pack.context.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    if let Some(p) = source_file {
        obj.insert("source_file".into(), json!(p.display().to_string()));
    }
    let mut effective_fields: Vec<&'static str> = Vec::new();
    let mut saved_only_fields: Vec<&'static str> = Vec::new();
    let c = &pack.context;
    if c.domain.is_some() { effective_fields.push("domain"); }
    if c.base_unit.is_some() { effective_fields.push("base_unit"); }
    if c.scale.is_some() { effective_fields.push("scale"); }
    if c.general_standard.is_some() { effective_fields.push("general_standard"); }
    if c.projection.is_some() { effective_fields.push("projection"); }
    if c.closure_policy.is_some() { saved_only_fields.push("closure_policy"); }
    if c.target_frame.is_some() { saved_only_fields.push("target_frame"); }
    if !c.layer_style_mapping.is_empty() { saved_only_fields.push("layer_style_mapping"); }
    if !c.titleblock_slot_map.is_empty() { saved_only_fields.push("titleblock_slot_map"); }
    if !c.anonymous_block_map.is_empty() { saved_only_fields.push("anonymous_block_map"); }
    if !c.shx_dirs.is_empty() { saved_only_fields.push("shx_dirs"); }
    if !c.xref_map.is_empty() { saved_only_fields.push("xref_map"); }
    if c.encoding.is_some() { saved_only_fields.push("encoding"); }
    if c.seismic_grade.is_some() { saved_only_fields.push("seismic_grade"); }
    if let Ok(ctx_val) = serde_json::to_value(&pack.context) {
        obj.insert("context".into(), ctx_val);
    }
    obj.insert("effective_fields".into(), json!(effective_fields));
    if !saved_only_fields.is_empty() {
        obj.insert("saved_only_fields".into(), json!(saved_only_fields));
    }
    Some(Value::Object(obj))
}

/// Parse an optional comma-separated `--fields` list into a lookup set.
pub fn parse_fields_set(fields: Option<&str>) -> Option<HashSet<String>> {
    let raw = fields?;
    let set: HashSet<String> = raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if set.is_empty() {
        None
    } else {
        Some(set)
    }
}

/// Determine effective unit override and linear scale for `measure` by consulting
/// explicit CLI/MCP args first and falling back to `pack.context` priors.
///
/// Returns `(effective_unit, effective_scale, unit_from_context)`.
pub fn resolve_measure_priors<'a>(
    explicit_unit: Option<&'a str>,
    explicit_scale: Option<f64>,
    pack: &'a RulePack,
) -> (Option<&'a str>, Option<f64>, bool) {
    let unit_is_explicit = explicit_unit
        .map(|u| {
            let t = u.trim();
            !t.is_empty() && !t.eq_ignore_ascii_case("auto")
        })
        .unwrap_or(false);

    let (eff_unit, unit_from_context) = if unit_is_explicit {
        (explicit_unit, false)
    } else if let Some(ref ctx_unit) = pack.context.base_unit {
        (Some(ctx_unit.as_str()), true)
    } else {
        (explicit_unit, false)
    };

    let eff_scale = explicit_scale.or(pack.context.scale);
    (eff_unit, eff_scale, unit_from_context)
}

/// Mark `measure` output with `"units_source": "context_verified"` (and confidence tag)
/// when the active physical unit came from `ProjectContext`.
pub fn mark_measure_context_verified(obj: &mut Map<String, Value>, unit_from_context: bool) {
    if !unit_from_context {
        return;
    }
    obj.insert("units_source".into(), json!("context_verified"));
    if obj
        .get("total_net_area_m2")
        .is_some_and(|v| v.is_number())
    {
        obj.insert(
            "area_m2_confidence".into(),
            json!(cad_plugin_api::CONFIDENCE_CONTEXT_VERIFIED),
        );
    }
}

/// Determine effective audit domain (`"core"`, `"aec"`, or `"mcad"`), allowing
/// `pack.context.domain` to auto-select `"aec"` or `"mcad"` when the caller left
/// `--domain` at default `"core"` (or `"auto"`).
pub fn resolve_audit_domain<'a>(explicit_domain: &'a str, pack: &RulePack) -> &'a str {
    let norm = explicit_domain.trim();
    if norm.eq_ignore_ascii_case("core") || norm.eq_ignore_ascii_case("auto") {
        if let Some(ref ctx_dom) = pack.context.domain {
            let low = ctx_dom.trim().to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "aec" | "aec_arch" | "aec_struct" | "structural" | "mep" | "civil"
            ) {
                return "aec";
            }
            if matches!(low.as_str(), "mcad" | "mcad_part" | "mechanical") {
                return "mcad";
            }
        }
        return "core";
    }
    explicit_domain
}

/// CLI and MCP use the same evidence for units and rule-pack context.
pub fn finalize_measure_json(
    val: &mut Value,
    file: &str,
    unit_from_context: bool,
    source_file: Option<&Path>,
    pack: &RulePack,
) -> Result<(), String> {
    let cached = crate::load_cad_doc_cached(file)?;
    let snap = summary_inputs(val);
    let obj = val.as_object_mut().ok_or("missing measure summary")?;
    mark_measure_context_verified(obj, unit_from_context);
    if unit_from_context {
        if let Some(layouts) = obj.get_mut("layouts_data").and_then(Value::as_array_mut) {
            for layout in layouts.iter_mut().filter_map(Value::as_object_mut) {
                mark_measure_context_verified(layout, true);
            }
        }
    }
    if obj.get("only").and_then(Value::as_str) != Some("lengths") {
        attach_measure_native_enrichments(obj, &cached.doc);
    }
    attach_elicitation_and_context(
        obj, VerbKind::Measure, &cached.doc, Some(&snap), None, source_file, pack, None,
    );
    Ok(())
}

/// Copy only signals consumed by build_scene_summary_view, never entity, text or layout arrays.
pub fn summary_inputs(value: &Value) -> Value {
    let mut signals = Map::new();
    for name in ["file", "bbox", "sheet_bbox", "missing_shx_fonts", "xref_status",
        "dim_anomalies", "calibrated_scale", "frames", "title_block"] {
        if let Some(v) = value.get(name) {
            signals.insert(name.to_owned(), v.clone());
        }
    }
    if let Some(inner) = value.get("inspect") {
        signals.insert("inspect".into(), summary_inputs(inner));
    }
    Value::Object(signals)
}

fn extract_bbox_from_value(val: &Value) -> Option<[f64; 4]> {
    let try_node = |v: &Value| -> Option<[f64; 4]> {
        if let Some(arr) = v.as_array() {
            if arr.len() >= 4 {
                let x0 = arr[0].as_f64()?;
                let y0 = arr[1].as_f64()?;
                let x1 = arr[2].as_f64()?;
                let y1 = arr[3].as_f64()?;
                if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                    return Some([x0, y0, x1, y1]);
                }
            }
        } else if let Some(obj) = v.as_object() {
            let x0 = obj.get("xmin")?.as_f64()?;
            let y0 = obj.get("ymin")?.as_f64()?;
            let x1 = obj.get("xmax")?.as_f64()?;
            let y1 = obj.get("ymax")?.as_f64()?;
            if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                return Some([x0, y0, x1, y1]);
            }
        }
        None
    };

    if let Some(b) = val.get("sheet_bbox").and_then(try_node) {
        return Some(b);
    }
    if let Some(b) = val.get("bbox").and_then(try_node) {
        return Some(b);
    }
    if let Some(ins) = val.get("inspect") {
        if let Some(b) = ins.get("sheet_bbox").and_then(try_node) {
            return Some(b);
        }
        if let Some(b) = ins.get("bbox").and_then(try_node) {
            return Some(b);
        }
    }
    None
}

fn compute_doc_quick_bbox(doc: &CadDocument) -> Option<[f64; 4]> {
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut push_pt = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() && x.abs() < 1e12 && y.abs() < 1e12 {
            if x < xmin {
                xmin = x;
            }
            if y < ymin {
                ymin = y;
            }
            if x > xmax {
                xmax = x;
            }
            if y > ymax {
                ymax = y;
            }
        }
    };

    for ent in doc.model_space_entities() {
        match ent {
            EntityType::Line(l) => {
                push_pt(l.start.x, l.start.y);
                push_pt(l.end.x, l.end.y);
            }
            EntityType::LwPolyline(pl) => {
                for v in &pl.vertices {
                    push_pt(v.location.x, v.location.y);
                }
            }
            EntityType::Polyline2D(pl) => {
                for v in &pl.vertices {
                    push_pt(v.location.x, v.location.y);
                }
            }
            EntityType::Circle(c) => {
                let r = c.radius.abs();
                push_pt(c.center.x - r, c.center.y - r);
                push_pt(c.center.x + r, c.center.y + r);
            }
            EntityType::Arc(a) => {
                let r = a.radius.abs();
                push_pt(a.center.x - r, a.center.y - r);
                push_pt(a.center.x + r, a.center.y + r);
            }
            EntityType::Text(t) => push_pt(t.insertion_point.x, t.insertion_point.y),
            EntityType::MText(m) => push_pt(m.insertion_point.x, m.insertion_point.y),
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                push_pt(ins.insert_point.x, ins.insert_point.y);
            }
            EntityType::Point(p) => push_pt(p.location.x, p.location.y),
            _ => {}
        }
    }

    if xmin.is_finite() && xmax > xmin && ymax > ymin {
        Some([xmin, ymin, xmax, ymax])
    } else {
        None
    }
}

/// Compute real `parallel_pair_ratio` and `long_line_ratio` for a set of 2D segments
/// using an R*-Tree spatial index (deterministic, zero hardcoded stubs).
fn compute_cluster_segment_ratios(
    segs: &[([f64; 2], [f64; 2])],
    sheet_diag: f64,
    med_h: f64,
) -> (f64, f64) {
    let segs_owned: Vec<([f64; 2], [f64; 2])>;
    let segs = if segs.len() > 1500 {
        let stride = (segs.len() / 1500).max(1);
        segs_owned = segs.iter().step_by(stride).take(1500).copied().collect();
        segs_owned.as_slice()
    } else {
        segs
    };
    let n = segs.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    let long_thresh = (0.25 * sheet_diag).max(1e-9);
    let min_sep = (0.5 * med_h).max(1e-9);
    let max_sep = (8.0 * med_h).max(min_sep * 2.0);

    let mut long_count = 0usize;
    let mut lengths = Vec::with_capacity(n);
    let mut dirs = Vec::with_capacity(n);
    let mut rtree_items = Vec::with_capacity(n);

    for (i, &(a, b)) in segs.iter().enumerate() {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        lengths.push(len);
        if len >= long_thresh {
            long_count += 1;
        }
        if len > 1e-6 {
            dirs.push([dx / len, dy / len]);
            rtree_items.push(GeomWithData::new(
                Rectangle::from_corners(
                    [a[0].min(b[0]), a[1].min(b[1])],
                    [a[0].max(b[0]), a[1].max(b[1])],
                ),
                i,
            ));
        } else {
            dirs.push([0.0, 0.0]);
        }
    }

    let tree = RTree::bulk_load(rtree_items);
    let mut has_pair = vec![false; n];
    let cos_5deg = 5.0_f64.to_radians().cos();

    for (i, &(a, b)) in segs.iter().enumerate() {
        let li = lengths[i];
        if li <= 1e-6 {
            continue;
        }
        let ui = dirs[i];
        let ni = [-ui[1], ui[0]];
        let env = AABB::from_corners(
            [a[0].min(b[0]) - max_sep, a[1].min(b[1]) - max_sep],
            [a[0].max(b[0]) + max_sep, a[1].max(b[1]) + max_sep],
        );
        for hit in tree.locate_in_envelope_intersecting(env) {
            let j = hit.data;
            if j <= i {
                continue;
            }
            let lj = lengths[j];
            if lj <= 1e-6 {
                continue;
            }
            let uj = dirs[j];
            if (ui[0] * uj[0] + ui[1] * uj[1]).abs() < cos_5deg {
                continue;
            }
            let (ja, jb) = segs[j];
            let mx = 0.5 * (ja[0] + jb[0]) - a[0];
            let my = 0.5 * (ja[1] + jb[1]) - a[1];
            let perp = (mx * ni[0] + my * ni[1]).abs();
            if perp < min_sep || perp > max_sep {
                continue;
            }
            let ta0 = 0.0_f64;
            let ta1 = li;
            let tb0 = (ja[0] - a[0]) * ui[0] + (ja[1] - a[1]) * ui[1];
            let tb1 = (jb[0] - a[0]) * ui[0] + (jb[1] - a[1]) * ui[1];
            let lo = ta0.max(tb0.min(tb1));
            let hi = ta1.min(tb0.max(tb1));
            let overlap = (hi - lo).max(0.0);
            if overlap >= 0.60 * li.min(lj) {
                has_pair[i] = true;
                has_pair[j] = true;
            }
        }
    }

    let pair_count = has_pair.iter().filter(|&&v| v).count();
    (pair_count as f64 / n as f64, long_count as f64 / n as f64)
}

/// Build an open-segment dangling-endpoint gap histogram using an R*-Tree.
fn compute_open_gap_histogram(
    segs: &[([f64; 2], [f64; 2])],
    unit_to_mm: f64,
) -> Vec<GapHistogramBucket> {
    if segs.len() < 2 {
        return Vec::new();
    }
    if !unit_to_mm.is_finite() || unit_to_mm <= 0.0 {
        return Vec::new();
    }
    let scale = unit_to_mm;
    let q_eps = 0.04 / scale;
    let q_key = |p: [f64; 2]| -> (i64, i64) {
        ((p[0] / q_eps).round() as i64, (p[1] / q_eps).round() as i64)
    };

    let mut deg: HashMap<(i64, i64), usize> = HashMap::with_capacity(segs.len() * 2);
    for &(a, b) in segs {
        *deg.entry(q_key(a)).or_insert(0) += 1;
        *deg.entry(q_key(b)).or_insert(0) += 1;
    }

    #[derive(Clone, Copy)]
    struct DanglingEp {
        pt: [f64; 2],
        dir: [f64; 2],
        seg_idx: usize,
    }

    let mut dangles: Vec<DanglingEp> = Vec::new();
    for (idx, &(a, b)) in segs.iter().enumerate() {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 0. {
            continue;
        }
        let u = [dx / len, dy / len];
        if deg.get(&q_key(a)).copied().unwrap_or(0) == 1 {
            dangles.push(DanglingEp {
                pt: a,
                dir: [-u[0], -u[1]],
                seg_idx: idx,
            });
        }
        if deg.get(&q_key(b)).copied().unwrap_or(0) == 1 {
            dangles.push(DanglingEp {
                pt: b,
                dir: u,
                seg_idx: idx,
            });
        }
    }
    if dangles.len() < 2 {
        return Vec::new();
    }
    if dangles.len() > 2_000 {
        let stride = (dangles.len() / 2_000).max(1);
        dangles = dangles.into_iter().step_by(stride).take(2_000).collect();
    }

    let items: Vec<GeomWithData<[f64; 2], usize>> = dangles
        .iter()
        .enumerate()
        .map(|(i, d)| GeomWithData::new(d.pt, i))
        .collect();
    let tree = RTree::bulk_load(items);

    const BINS: &[(f64, f64)] = &[
        (0.05, 2.5),
        (2.5, 25.0),
        (25.0, 200.0),
        (200.0, 600.0),
        (600.0, 1500.0),
    ];
    let max_search_cad = 1500.0 / scale;
    let mut counts = [0usize; 5];
    let mut parallel_hits = [0usize; 5];
    let mut visited_pairs: HashSet<(usize, usize)> = HashSet::new();
    let cos_10deg = 10.0_f64.to_radians().cos();

    for (i, d) in dangles.iter().enumerate() {
        let env = AABB::from_corners(
            [d.pt[0] - max_search_cad, d.pt[1] - max_search_cad],
            [d.pt[0] + max_search_cad, d.pt[1] + max_search_cad],
        );
        let mut best_j: Option<(usize, f64, bool)> = None;
        for hit in tree.locate_in_envelope(env) {
            let j = hit.data;
            if j == i || dangles[j].seg_idx == d.seg_idx {
                continue;
            }
            let dist_cad = (dangles[j].pt[0] - d.pt[0]).hypot(dangles[j].pt[1] - d.pt[1]);
            let dist_mm = dist_cad * scale;
            if dist_mm < 0.05 || dist_mm > 1500.0 {
                continue;
            }
            let aligned =
                (d.dir[0] * dangles[j].dir[0] + d.dir[1] * dangles[j].dir[1]).abs() >= cos_10deg;
            if best_j.map(|(_, bd, _)| dist_mm < bd).unwrap_or(true) {
                best_j = Some((j, dist_mm, aligned));
            }
        }
        if let Some((j, dist_mm, aligned)) = best_j {
            let pair = if i < j { (i, j) } else { (j, i) };
            if visited_pairs.insert(pair) {
                for (bi, &(lo, hi)) in BINS.iter().enumerate() {
                    if dist_mm >= lo && dist_mm <= hi {
                        counts[bi] += 1;
                        if aligned {
                            parallel_hits[bi] += 1;
                        }
                        break;
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for (bi, &(lo, hi)) in BINS.iter().enumerate() {
        if counts[bi] > 0 {
            out.push(GapHistogramBucket {
                gap_min: lo,
                gap_max: hi,
                count: counts[bi],
                between_parallel_lines_ratio: parallel_hits[bi] as f64 / counts[bi] as f64,
            });
        }
    }
    out
}

fn dim_text_has_tolerance(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    let up = s.to_ascii_uppercase();
    if s.contains('±')
        || up.contains("%%P")
        || up.contains("\\S")
        || up.contains("+/-")
        || up.contains("+0.")
        || up.contains("-0.")
        || up.contains("MIN")
        || up.contains("MAX")
    {
        return true;
    }
    let bytes = s.as_bytes();
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i - 1].is_ascii_digit()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1].is_ascii_digit()
        {
            return true;
        }
    }
    false
}

/// Build a read-only [`SceneSummaryView`] from a loaded [`CadDocument`] plus optional
/// primary verb JSON output and frame summaries for epistemic ambiguity evaluation.
pub fn build_scene_summary_view(
    doc: &CadDocument,
    primary_json: Option<&Value>,
    frames_brief_opt: Option<Vec<FrameSummaryBrief>>,
) -> SceneSummaryView {
    scene_summary(doc, primary_json, frames_brief_opt, None)
}

fn scene_summary(
    doc: &CadDocument,
    primary_json: Option<&Value>,
    frames_brief_opt: Option<Vec<FrameSummaryBrief>>,
    questions: Option<VerbKind>,
) -> SceneSummaryView {
    // Only measurement and audit need domain scores and gap distributions.
    // None requests the full plugin view, including stroke recognition.
    let need_domain = matches!(questions, None | Some(VerbKind::Measure | VerbKind::Audit));
    let sheet_bbox = primary_json
        .and_then(extract_bbox_from_value)
        .or_else(|| compute_doc_quick_bbox(doc));

    let insunits = doc.header.insertion_units;
    let mut layer_distribution: BTreeMap<String, usize> = BTreeMap::new();
    let mut text_heights: Vec<f64> = Vec::new();
    #[derive(Default)]
    struct StyleSamples {
        count: usize,
        segments: Vec<([f64; 2], [f64; 2])>,
    }
    type Styles = BTreeMap<(i16, i32, String), StyleSamples>;
    struct OpenSamples {
        count: usize,
        // The traversal budget also applies when the consumer needs no geometry.
        segments: Option<Vec<([f64; 2], [f64; 2])>>,
    }
    let mut styles = Styles::new();
    let gap_unit = model_unit_mm(insunits);
    let mut open = OpenSamples {
        count: 0, segments: (need_domain && gap_unit.is_some()).then(Vec::new),
    };
    let mut anonymous_block_frequency: BTreeMap<String, AnonymousBlockStat> = BTreeMap::new();
    let mut text_count = 0usize;
    let mut dim_count = 0usize;
    let mut dim_ratios: Vec<f64> = Vec::new();
    let mut has_untoleranced_dims = false;
    let mut has_general_tolerance_note = false;
    let mut has_seismic_grade_note = false;
    let mut has_concrete_grade_note = false;

    const MAX_COLLECT_SEGS: usize = 24_000;
    const MAX_REC_DEPTH: usize = 8;

    let mut check_note_text = |raw: &str| {
        let up = raw.to_ascii_uppercase();
        if up.contains("GB/T 1804") || up.contains("GBT1804") || up.contains("ISO 2768") {
            has_general_tolerance_note = true;
        }
        if crate::cad_protocol::is_seismic_grade_note_via_hook(raw) {
            has_seismic_grade_note = true;
        }
        if up.contains("C25")
            || up.contains("C30")
            || up.contains("C35")
            || up.contains("C40")
            || up.contains("C45")
            || up.contains("C50")
        {
            has_concrete_grade_note = true;
        }
    };

    #[allow(clippy::too_many_arguments)]
    fn visit_entity_rec(
        doc: &CadDocument,
        ent: &EntityType,
        mat: [f64; 6],
        parent_layer: &str,
        depth: usize,
        visited_blocks: &mut HashSet<String>,
        layer_distribution: &mut BTreeMap<String, usize>,
        text_heights: &mut Vec<f64>,
        styles: &mut Styles,
        open: &mut OpenSamples,
        anonymous_block_frequency: &mut BTreeMap<String, AnonymousBlockStat>,
        text_count: &mut usize,
        dim_count: &mut usize,
        dim_ratios: &mut Vec<f64>,
        has_untoleranced_dims: &mut bool,
        check_note_text: &mut impl FnMut(&str),
    ) {
        let common = ent.common();
        if common.invisible {
            return;
        }
        let raw_ly = if common.layer.is_empty() {
            "0"
        } else {
            common.layer.as_str()
        };
        let layer_name = if raw_ly == "0" && depth > 0 && !parent_layer.is_empty() {
            parent_layer.to_string()
        } else {
            raw_ly.to_string()
        };

        let xform = |x: f64, y: f64| -> [f64; 2] {
            [
                mat[0] * x + mat[1] * y + mat[4],
                mat[2] * x + mat[3] * y + mat[5],
            ]
        };
        let scale_mag = 0.5 * (mat[0].hypot(mat[2]) + mat[1].hypot(mat[3])).max(1e-9);

        let zero_key = if layer_name == "0" {
            let aci = common.color.approximate_index();
            let lw_mm = common.line_weight.millimeters().unwrap_or(0.25);
            let lw_bucket_100 = (lw_mm * 100.0).round() as i32;
            let lt = if common.linetype.is_empty() {
                "BYLAYER".to_string()
            } else {
                common.linetype.to_ascii_uppercase()
            };
            Some((aci, lw_bucket_100, lt))
        } else {
            None
        };

        if depth == 0 {
            *layer_distribution.entry(layer_name.clone()).or_insert(0) += 1;
        }
        let mut style = zero_key.filter(|_| depth == 0 || !cad_kernel::is_insert(ent))
            .map(|key| {
                let samples = styles.entry(key).or_default();
                samples.count += 1;
                samples
            });

        let mut push_seg = |a: [f64; 2], b: [f64; 2], is_open: bool| {
            if !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()) {
                return;
            }
            if a == b {
                return;
            }
            if is_open && open.count < MAX_COLLECT_SEGS {
                open.count += 1;
                if let Some(segments) = &mut open.segments {
                    segments.push((a, b));
                }
            }
            if let Some(samples) = &mut style {
                if samples.segments.len() < 4000 {
                    samples.segments.push((a, b));
                }
            }
        };

        fn polyline(
            mut points: impl ExactSizeIterator<Item = [f64; 2]>,
            closed: bool,
            mut emit: impl FnMut([f64; 2], [f64; 2], bool),
        ) {
            let close_edge = closed && points.len() >= 3;
            let Some(first) = points.next() else { return };
            let mut prev = first;
            for point in points {
                emit(prev, point, !closed);
                prev = point;
            }
            if close_edge {
                emit(prev, first, false);
            }
        }

        match ent {
            EntityType::Line(l) => {
                push_seg(xform(l.start.x, l.start.y), xform(l.end.x, l.end.y), true);
            }
            EntityType::LwPolyline(pl) => polyline(
                pl.vertices.iter().map(|v| xform(v.location.x, v.location.y)),
                pl.is_closed, push_seg,
            ),
            EntityType::Polyline2D(pl) => polyline(
                pl.vertices.iter().map(|v| xform(v.location.x, v.location.y)),
                pl.is_closed(), push_seg,
            ),
            EntityType::Text(t) => {
                if !t.value.trim().is_empty() {
                    *text_count += 1;
                    check_note_text(&t.value);
                }
                let h = t.height * scale_mag;
                if h.is_finite() && h > 1e-6 && h < 1e7 {
                    text_heights.push(h);
                }
            }
            EntityType::MText(m) => {
                if !m.value.trim().is_empty() {
                    *text_count += 1;
                    check_note_text(&m.value);
                }
                let h = m.height * scale_mag;
                if h.is_finite() && h > 1e-6 && h < 1e7 {
                    text_heights.push(h);
                }
            }
            EntityType::AttributeEntity(a) => {
                if !a.value.trim().is_empty() {
                    *text_count += 1;
                    check_note_text(&a.value);
                }
                let h = a.height * scale_mag;
                if h.is_finite() && h > 1e-6 && h < 1e7 {
                    text_heights.push(h);
                }
            }
            EntityType::Dimension(d) => {
                *dim_count += 1;
                let eff = crate::effective_dim(doc, d, scale_mag);
                if !eff.angular {
                    if eff.measured_cad > 1e-6
                        && eff.shown_numeric.is_finite()
                        && eff.shown_numeric > 1e-6
                    {
                        let ratio = eff.shown_numeric / eff.measured_cad;
                        if ratio.is_finite() && ratio > 1e-4 && ratio < 1e5 {
                            dim_ratios.push(ratio);
                        }
                    }
                    if !dim_text_has_tolerance(&eff.shown_text)
                        && !dim_text_has_tolerance(&eff.override_raw)
                    {
                        *has_untoleranced_dims = true;
                    }
                }
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                for att in &ins.attributes {
                    if !att.flags.invisible && !att.value.trim().is_empty() {
                        *text_count += 1;
                        check_note_text(&att.value);
                        let h = att.height * scale_mag;
                        if h.is_finite() && h > 1e-6 && h < 1e7 {
                            text_heights.push(h);
                        }
                    }
                }
                if depth == 0 {
                    let bn_up = ins.block_name.to_ascii_uppercase();
                    if bn_up.starts_with("A$C") || bn_up.starts_with("*U") {
                        let entry = anonymous_block_frequency
                            .entry(ins.block_name.clone())
                            .or_default();
                        entry.count += 1;
                    }
                }
                if depth < MAX_REC_DEPTH && open.count < MAX_COLLECT_SEGS {
                    cad_kernel::walk_insert_entities_rec(
                        doc,
                        ins,
                        mat,
                        &layer_name,
                        depth,
                        MAX_REC_DEPTH,
                        64,
                        visited_blocks,
                        &mut |sub, child_mat, eff_parent, next_depth, active_visited| {
                            if open.count < MAX_COLLECT_SEGS {
                                visit_entity_rec(
                                    doc,
                                    sub,
                                    child_mat,
                                    eff_parent,
                                    next_depth,
                                    active_visited,
                                    layer_distribution,
                                    text_heights,
                                    styles,
                                    open,
                                    anonymous_block_frequency,
                                    text_count,
                                    dim_count,
                                    dim_ratios,
                                    has_untoleranced_dims,
                                    check_note_text,
                                );
                            }
                        },
                    );
                }
            }
            _ => {}
        }
    }

    let mut visited_blocks = HashSet::new();
    for ent in doc.model_space_entities() {
        visit_entity_rec(
            doc,
            ent,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            "0",
            0,
            &mut visited_blocks,
            &mut layer_distribution,
            &mut text_heights,
            &mut styles,
            &mut open,
            &mut anonymous_block_frequency,
            &mut text_count,
            &mut dim_count,
            &mut dim_ratios,
            &mut has_untoleranced_dims,
            &mut check_note_text,
        );
    }

    let median_text_height = if !text_heights.is_empty() {
        text_heights.sort_by(|a, b| a.total_cmp(b));
        Some(text_heights[text_heights.len() / 2])
    } else {
        None
    };

    let sheet_diag = sheet_bbox
        .map(|b| (b[2] - b[0]).hypot(b[3] - b[1]))
        .filter(|d| d.is_finite() && *d > 1e-12)
        .unwrap_or_else(|| {
            let (mut x0, mut y0, mut x1, mut y1) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for samples in styles.values() {
                for &(a, b) in &samples.segments {
                    x0 = x0.min(a[0]).min(b[0]);
                    y0 = y0.min(a[1]).min(b[1]);
                    x1 = x1.max(a[0]).max(b[0]);
                    y1 = y1.max(a[1]).max(b[1]);
                }
            }
            let d = if x0.is_finite() && x1 >= x0 && y1 >= y0 {
                (x1 - x0).hypot(y1 - y0)
            } else {
                0.0
            };
            if d.is_finite() && d > 1e-12 {
                d
            } else {
                median_text_height.map(|h| h * 200.0).unwrap_or(1.0)
            }
        });
    let eff_med_h = median_text_height
        .filter(|&h| h.is_finite() && h > 1e-12)
        .unwrap_or_else(|| (sheet_diag * 0.005).max(1e-9));

    let mut zero_layer_style_histogram: Vec<ZeroLayerStyleCluster> = styles
        .into_iter()
        .map(|((aci_color, lw_100, linetype), samples)| {
            let entity_count = samples.count;
            let (parallel_pair_ratio, long_line_ratio) =
                compute_cluster_segment_ratios(&samples.segments, sheet_diag, eff_med_h);
            ZeroLayerStyleCluster {
                aci_color,
                lineweight_bucket_mm: (lw_100 as f64) / 100.0,
                linetype,
                entity_count,
                parallel_pair_ratio,
                long_line_ratio,
            }
        })
        .collect();
    zero_layer_style_histogram.sort_by(|a, b| b.entity_count.cmp(&a.entity_count));
    zero_layer_style_histogram.truncate(16);

    // Extract optional signals from primary_json (e.g. inspect / audit / measure output).
    let inner_root = primary_json
        .and_then(|v| v.get("inspect"))
        .or(primary_json);

    let mut missing_shx_fonts: Vec<String> = Vec::new();
    let mut blocked_xrefs: Vec<String> = Vec::new();
    let mut overridden_dims = 0usize;
    let mut calibrated_unit_hint: Option<String> = None;
    let mut median_dim_ratio_from_json: Option<f64> = None;

    if let Some(root) = inner_root {
        if let Some(arr) = root.get("missing_shx_fonts").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    if !s.trim().is_empty() {
                        missing_shx_fonts.push(s.to_string());
                    }
                }
            }
        }
        if let Some(arr) = root.get("xref_status").and_then(Value::as_array) {
            for item in arr {
                // Match real `XrefStatusItem` schema (`found: bool`, `blocked_by_sandbox: bool`,
                // `block_name`, `raw_xref_path`) as well as legacy `status`/`name`/`path` (#5.13).
                let not_found = item.get("found").and_then(Value::as_bool) == Some(false);
                let sandbox_blocked =
                    item.get("blocked_by_sandbox").and_then(Value::as_bool) == Some(true);
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let legacy_missing = status.eq_ignore_ascii_case("blocked")
                    || status.eq_ignore_ascii_case("missing")
                    || status.eq_ignore_ascii_case("sandbox_blocked");
                if not_found || sandbox_blocked || legacy_missing {
                    if let Some(name) = item
                        .get("block_name")
                        .or_else(|| item.get("raw_xref_path"))
                        .or_else(|| item.get("name"))
                        .or_else(|| item.get("path"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        blocked_xrefs.push(name.to_string());
                    }
                }
            }
        }
        if let Some(arr) = root.get("dim_anomalies").and_then(Value::as_array) {
            overridden_dims = arr.len();
        }
        if let Some(cs) = root.get("calibrated_scale") {
            if let Some(unit_name) = cs.get("inferred_unit").and_then(Value::as_str) {
                if !unit_name.is_empty() && !unit_name.eq_ignore_ascii_case("unitless") {
                    calibrated_unit_hint = Some(unit_name.to_string());
                }
            }
            // Match real `CalibratedScale` schema (`value`, `n_dims`, `spread`, `confidence`)
            // as well as legacy `median_ratio`/`scale_factor` (#5.13).
            if let Some(r) = cs
                .get("value")
                .or_else(|| cs.get("median_ratio"))
                .or_else(|| cs.get("scale_factor"))
                .and_then(Value::as_f64)
            {
                if r.is_finite() && r > 0.0 {
                    median_dim_ratio_from_json = Some(r);
                }
            }
        }
        if calibrated_unit_hint.is_none() {
            if let Some(unit_name) = root
                .get("units")
                .and_then(|u| u.get("name"))
                .and_then(Value::as_str)
            {
                if !unit_name.is_empty() && !unit_name.eq_ignore_ascii_case("unitless") {
                    calibrated_unit_hint = Some(unit_name.to_string());
                }
            }
        }
    }

    let median_dim_ratio = median_dim_ratio_from_json.or_else(|| {
        if dim_ratios.is_empty() {
            None
        } else {
            dim_ratios.sort_by(|a, b| a.total_cmp(b));
            Some(dim_ratios[dim_ratios.len() / 2])
        }
    });

    // Inferred unit hints are for the user's calibration question only.
    let gap_histogram = open.segments.as_deref().zip(gap_unit)
        .map(|(segments, scale)| compute_open_gap_histogram(segments, scale))
        .unwrap_or_default();

    let frames_brief: Vec<FrameSummaryBrief> = if let Some(fb) = frames_brief_opt {
        fb
    } else if let Some(arr) = inner_root
        .and_then(|r| r.get("frames"))
        .and_then(|f| f.get("frames"))
        .and_then(Value::as_array)
    {
        arr.iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let bb = f.get("bbox").and_then(Value::as_array)?;
                if bb.len() < 4 {
                    return None;
                }
                let bbox = [
                    bb[0].as_f64()?,
                    bb[1].as_f64()?,
                    bb[2].as_f64()?,
                    bb[3].as_f64()?,
                ];
                let frame_id = f
                    .get("drawing_no")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("frame_{}", i + 1));
                let title_hint = f
                    .get("drawing_title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string);
                Some(FrameSummaryBrief {
                    frame_id,
                    bbox,
                    title_hint,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let detected_frame_count = frames_brief.len();

    let enabler_reg = default_enabler_registry();
    let custom_classes: Vec<String> = doc
        .classes
        .iter()
        .filter(|c| {
            enabler_reg.lookup(&c.dxf_name, &c.cpp_class_name).is_some()
                || c.dxf_name.to_ascii_uppercase().contains("PROXY")
        })
        .map(|c| c.dxf_name.clone())
        .take(32)
        .collect();

    let dwg_codepage = {
        let cp = doc.header.code_page.trim();
        if cp.is_empty() {
            None
        } else {
            Some(cp.to_string())
        }
    };

    // Real signal 1: missing underlays (PDF/DWF/DGN) referenced by UnderlayDefinition objects
    let mut missing_underlays: Vec<String> = Vec::new();
    let host_dir = primary_json
        .and_then(|v| {
            v.get("file")
                .or_else(|| v.get("inspect").and_then(|i| i.get("file")))
                .or_else(|| v.get("probe").and_then(|p| p.get("path")))
                .or_else(|| {
                    v.get("inspect")
                        .and_then(|i| i.get("probe"))
                        .and_then(|p| p.get("path"))
                })
                .and_then(Value::as_str)
        })
        .map(PathBuf::from)
        .and_then(|p| p.parent().map(Path::to_path_buf));
    for ent in doc.entities() {
        if let EntityType::Underlay(ul) = ent {
            if let Some(acadrust::objects::ObjectType::UnderlayDefinition(def)) =
                doc.objects.get(&ul.definition_handle)
            {
                let raw = def.file_path.trim();
                if raw.is_empty() {
                    continue;
                }
                let p = Path::new(raw);
                let exists = p.is_file()
                    || host_dir.as_ref().is_some_and(|dir| {
                        dir.join(raw).is_file()
                            || raw
                                .replace('\\', "/")
                                .rsplit('/')
                                .find(|seg| !seg.is_empty())
                                .is_some_and(|bn| {
                                    dir.join(bn).is_file()
                                        || ["underlays", "pdf", "assets", "xrefs"]
                                            .iter()
                                            .any(|sub| dir.join(sub).join(bn).is_file())
                                })
                    });
                if !exists && !missing_underlays.iter().any(|x| x == raw) {
                    missing_underlays.push(raw.to_string());
                }
            }
        }
    }

    // Real signal 2: R14 / ANSI_1252 high-byte mojibake suspicion
    let is_legacy_cp = dwg_codepage
        .as_deref()
        .map(|cp| {
            let up = cp.to_ascii_uppercase();
            up.contains("1252") || up.contains("8859")
        })
        .unwrap_or(false)
        || matches!(
            doc.version,
            acadrust::DxfVersion::AC1009 | acadrust::DxfVersion::AC1012 | acadrust::DxfVersion::AC1014
        );
    let r14_high_byte_suspicion = if is_legacy_cp {
        let mut latin1_hi_hits = 0usize;
        for ent in doc.model_space_entities().take(2000) {
            let txt_opt: Option<&str> = match ent {
                EntityType::Text(t) => Some(t.value.as_str()),
                EntityType::MText(m) => Some(m.value.as_str()),
                _ => None,
            };
            if let Some(s) = txt_opt {
                if s.chars().any(|c| ('\u{0080}'..='\u{00FF}').contains(&c))
                    && !s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
                {
                    latin1_hi_hits += 1;
                    if latin1_hi_hits >= 2 {
                        break;
                    }
                }
            }
        }
        latin1_hi_hits >= 2
    } else {
        false
    };

    // Real signal 3: headerless titleblock cells (raw_cells present, all structured slots empty)
    let mut headerless_titleblock_cells: Vec<String> = Vec::new();
    if let Some(tb) = primary_json.and_then(|v| v.get("title_block")).and_then(Value::as_object) {
        let any_structured = ["drawing_title", "drawing_no", "scale", "date", "author"]
            .iter()
            .any(|k| {
                tb.get(*k)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            });
        if !any_structured {
            if let Some(cells) = tb
                .get("raw_cells")
                .or_else(|| tb.get("title_block_raw_cells"))
                .and_then(Value::as_array)
            {
                for c in cells {
                    let owned: String;
                    let s = if let Some(st) = c
                        .as_str()
                        .or_else(|| c.get("text").and_then(Value::as_str))
                    {
                        st.trim()
                    } else if let Some(arr) = c.as_array() {
                        let k = arr.first().and_then(Value::as_str).map(str::trim).unwrap_or("");
                        let v = arr.get(1).and_then(Value::as_str).map(str::trim).unwrap_or("");
                        owned = match (k.is_empty(), v.is_empty()) {
                            (false, false) => format!("{k}: {v}"),
                            (false, true) => k.to_string(),
                            (true, false) => v.to_string(),
                            (true, true) => String::new(),
                        };
                        owned.as_str()
                    } else {
                        ""
                    };
                    if !s.is_empty() && headerless_titleblock_cells.len() < 4 {
                        headerless_titleblock_cells.push(s.to_string());
                    }
                }
            }
        }
    }

    let mut view = SceneSummaryView {
        sheet_bbox,
        insunits,
        calibrating_dim_stats: CalibratedDimStats {
            total_dims: dim_count,
            overridden_dims,
            median_dim_ratio,
            calibrated_unit_hint,
            has_untoleranced_dims,
            has_general_tolerance_note,
            has_seismic_grade_note,
            has_concrete_grade_note,
        },
        median_text_height,
        layer_distribution,
        zero_layer_style_histogram,
        gap_histogram,
        anonymous_block_frequency,
        missing_shx_fonts,
        blocked_xrefs,
        missing_underlays,
        dwg_codepage,
        r14_high_byte_suspicion,
        detected_frame_count,
        frames_brief,
        headerless_titleblock_cells,
        text_count,
        stroke_cluster_count: if questions.is_none() && text_count <= 3 {
            detect_exploded_stroke_text(doc, &StrokeOcrConfig::default()).candidate_text_rois.len()
        } else {
            0
        },
        domain_scores: BTreeMap::new(),
        custom_classes,
    };
    if need_domain {
        view.domain_scores = crate::domains::default_domain_analyzer_registry().score_all(&view);
    }
    view
}

/// Evaluate epistemic ambiguities for a given verb, document, and active [`RulePack`].
/// Returns `Some(envelope)` strictly when `!envelope.questions.is_empty()`.
pub fn evaluate_elicitation(
    verb: VerbKind,
    doc: &CadDocument,
    primary_json: Option<&Value>,
    frames_brief: Option<Vec<FrameSummaryBrief>>,
    pack: &RulePack,
) -> Option<ElicitationEnvelope> {
    let summary = scene_summary(doc, primary_json, frames_brief, Some(verb));
    diagnose_scene_ambiguities_with_pack(verb, &summary, pack)
        .filter(|env| !env.questions.is_empty())
}

/// Attach `"elicitation"` (when non-empty) and `"context_applied"` (when non-empty)
/// onto `target_obj`, strictly respecting an optional `--fields` projection set.
#[allow(clippy::too_many_arguments)]
pub fn attach_elicitation_and_context(
    target_obj: &mut Map<String, Value>,
    verb: VerbKind,
    doc: &CadDocument,
    primary_for_summary: Option<&Value>,
    frames_brief: Option<Vec<FrameSummaryBrief>>,
    source_file: Option<&Path>,
    pack: &RulePack,
    fields_filter: Option<&HashSet<String>>,
) {
    let wants = |k: &str| fields_filter.map_or(true, |set| set.contains(k));

    if wants("context_applied") {
        if let Some(ctx_val) = build_context_applied_json(source_file, pack) {
            target_obj.insert("context_applied".into(), ctx_val);
        }
    }
    if wants("elicitation") {
        if let Some(envelope) =
            evaluate_elicitation(verb, doc, primary_for_summary, frames_brief, pack)
        {
            if let Ok(env_val) = serde_json::to_value(&envelope) {
                target_obj.insert("elicitation".into(), env_val);
            }
        }
    }
}

fn resolve_sheet_set_db(
    dwg_path: Option<&Path>,
    explicit_dst: Option<&Path>,
) -> Option<(PathBuf, acadrust::sheet_set::SheetSetDatabase)> {
    if let Some(p) = explicit_dst {
        if let Ok(db) = read_dst_database(p) {
            return Some((p.to_path_buf(), db));
        }
        return None;
    }
    let dir = dwg_path.and_then(|p| p.parent())?;
    let mut dsts: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("dst"))
        })
        .collect();
    if dsts.len() == 1 {
        let p = dsts.pop()?;
        if let Ok(db) = read_dst_database(&p) {
            return Some((p, db));
        }
    }
    None
}

/// Attach compact native AutoCAD enabler & stroke-OCR enrichments onto an `inspect`
/// JSON object, respecting optional `--fields` projection.
pub fn attach_inspect_native_enrichments(
    ins_obj: &mut Map<String, Value>,
    doc: &CadDocument,
    texts_total: usize,
    fields_filter: Option<&HashSet<String>>,
) {
    attach_inspect_native_enrichments_with_opts(ins_obj, doc, texts_total, fields_filter, None, None);
}

/// Extended variant of [`attach_inspect_native_enrichments`] supporting explicit/auto-discovered
/// `.dst` Sheet Set databases for live `AcSm` dynamic field evaluation and optional external
/// `CADPEEK_OCR_SIDECAR` execution on exploded stroke-text ROIs.
pub fn attach_inspect_native_enrichments_with_opts(
    ins_obj: &mut Map<String, Value>,
    doc: &CadDocument,
    texts_total: usize,
    fields_filter: Option<&HashSet<String>>,
    dwg_path: Option<&Path>,
    sheet_set_path: Option<&Path>,
) {
    let wants = |k: &str| fields_filter.map_or(true, |set| set.contains(k));

    if wants("dynamic_blocks") {
        let instances = extract_all_dynamic_blocks(doc);
        if !instances.is_empty() {
            let variants = group_dynamic_bom_variants(doc);
            ins_obj.insert(
                "dynamic_blocks".into(),
                json!({
                    "count": instances.len(),
                    "variants": variants,
                }),
            );
        }
    }

    if wants("evaluated_fields") {
        let resolved_dst = resolve_sheet_set_db(dwg_path, sheet_set_path);
        let eval_fields = evaluate_document_fields(doc, resolved_dst.as_ref().map(|(_, db)| db));
        if !eval_fields.is_empty() {
            if let Ok(v) = serde_json::to_value(&eval_fields) {
                ins_obj.insert("evaluated_fields".into(), v);
            }
            if let Some((dst_p, _)) = resolved_dst {
                ins_obj.insert(
                    "evaluated_fields_sheet_set".into(),
                    json!(dst_p.to_string_lossy()),
                );
            }
        }
    }

    if wants("vertical_classes") {
        let vc = inspect_vertical_classes(doc);
        if vc.has_arch
            || vc.has_civil3d
            || vc.has_map3d
            || !vc.arch_entities.is_empty()
            || !vc.civil_entities.is_empty()
            || !vc.vertical_objects.is_empty()
        {
            if let Ok(v) = serde_json::to_value(&vc) {
                ins_obj.insert("vertical_classes".into(), v);
            }
        }
    }

    if wants("annotative_scale") {
        let scales = list_document_scales(doc);
        let has_explicit_var = doc
            .drawing_variable("CANNOSCALE")
            .is_some_and(|s| !s.trim().is_empty())
            || !doc.header.current_annotation_scale.trim().is_empty();
        if !scales.is_empty() || has_explicit_var {
            let current = document_annotation_scale(doc);
            let anno_all_visible = document_anno_all_visible(doc);
            ins_obj.insert(
                "annotative_scale".into(),
                json!({
                    "current": current,
                    "anno_all_visible": anno_all_visible,
                    "scale_list_count": scales.len(),
                }),
            );
        }
    }

    if wants("exploded_stroke_text") && texts_total <= 3 {
        let diag = detect_exploded_stroke_text(doc, &StrokeOcrConfig::default());
        if diag.exploded_stroke_text_detected {
            if let Ok(mut v) = serde_json::to_value(&diag) {
                if let Some(obj) = v.as_object_mut() {
                    match StrokeOcrSidecarClient::from_env(std::time::Duration::from_secs(15)) {
                        Ok(client) => match client.recognize_rois(&diag.candidate_text_rois) {
                            Ok(rec) => {
                                obj.insert("ocr_status".into(), json!("recognized"));
                                obj.insert("recognized_texts".into(), json!(rec));
                            }
                            Err(e) => {
                                obj.insert("ocr_status".into(), json!("sidecar_error"));
                                obj.insert("ocr_error".into(), json!(e.to_string()));
                            }
                        },
                        Err(_) => {
                            obj.insert("ocr_status".into(), json!("sidecar_not_configured"));
                            obj.insert(
                                "ocr_hint".into(),
                                json!("Set CADPEEK_OCR_SIDECAR=/path/to/ocr_worker to run offline OCR on detected stroke ROIs"),
                            );
                        }
                    }
                }
                ins_obj.insert("exploded_stroke_text".into(), v);
            }
        }
    }

    // 1. ObjectDBX CustomObjectEnabler registry decoding backed by real
    //    `acadrust::classes::{arch, civil, map3d}`, `CadDocument::object_data`, and
    //    `protocol::decode_single_tarch_dxf_entity` (TArch / AcadArch / Civil3D / Map3D).
    if wants("custom_object_enablers") {
        let mut extra_tarch: std::collections::HashMap<u64, Value> =
            std::collections::HashMap::new();
        for ent in doc.entities() {
            if matches!(ent, EntityType::Unknown(_) | EntityType::Extended(_)) {
                if let Some(td) = crate::protocol::decode_single_tarch_dxf_entity_scaled(ent, doc.header.dim_scale) {
                    if let Ok(tv) = serde_json::to_value(&td) {
                        extra_tarch.insert(ent.common().handle.value(), tv);
                    }
                }
            }
        }
        let report = decode_document_custom_entities(doc, &extra_tarch, 2000, 16);
        if report.matched_total > 0 || report.unmatched_total > 0 {
            if let Ok(v) = serde_json::to_value(&report) {
                ins_obj.insert("custom_object_enablers".into(), v);
            }
        }
    }

    // 2. PDF/DGN/DWF Underlays, GeoData, and Map 3D ObjectData extraction
    if wants("underlays_and_gis") {
        let ug = extract_underlays_and_gis(doc);
        if let Ok(mut v) = serde_json::to_value(&ug) {
            let has_geodata = crate::tiles::normalize_underlays_geodata_json(doc, dwg_path, &mut v);
            if !ug.underlays.is_empty()
                || has_geodata
                || !ug.object_data_tables.is_empty()
                || !ug.object_data_records.is_empty()
            {
                ins_obj.insert("underlays_and_gis".into(), v);
            }
        }
    }

    // 3. Embedded AutoCAD `.las` Layer States summary
    if wants("layer_states") {
        let states = extract_document_layer_states(doc);
        if !states.is_empty() {
            if let Ok(v) = serde_json::to_value(&states) {
                ins_obj.insert("layer_states".into(), v);
            }
        }
    }

    // 4. Native upstream metadata: DWG preview thumbnail, FileDepList, Groups, MCAD AssocVariable/Constraints, Solid3D CSG history
    if wants("upstream_metadata") {
        let meta = extract_document_upstream_metadata(doc);
        if !meta.is_empty() {
            if let Ok(v) = serde_json::to_value(&meta) {
                ins_obj.insert("upstream_metadata".into(), v);
            }
        }
    }
}

/// Apply an external AutoCAD `.las` layer-state file into a mutable `CadDocument` (restoring
/// visibility/color/linetype/lineweight overrides onto matching layers).
pub fn apply_las_layer_state_to_doc(
    doc: &mut CadDocument,
    las_path: &Path,
) -> Result<(acadrust::Handle, usize), String> {
    let state = read_las_file(las_path)
        .map_err(|e| format!("Failed reading .las layer state '{}': {e}", las_path.display()))?;
    let (h, restored) = import_las_into_document(doc, state, true);
    Ok((h, restored.unwrap_or(0)))
}

/// Validate and stage (or execute when `MAIYULAO_ACCORE_BIN` is configured and `execute == true`)
/// an AutoCAD/ZWCAD headless plugin bridge invocation (`.arx`/`.dbx`/`.dll`/`.vlx`/`.fas`/`.lsp`).
pub fn stage_or_run_accore_plugin(
    dwg_path: &Path,
    plugin_paths: &[PathBuf],
    commands: &[String],
    execute_if_available: bool,
) -> Result<Value, String> {
    let mut kinds = Vec::with_capacity(plugin_paths.len());
    for p in plugin_paths {
        let k = validate_plugin_path(p)
            .map_err(|e| format!("Invalid plugin '{}': {e}", p.display()))?;
        kinds.push(format!("{k:?}"));
    }
    let host_bin = std::env::var("MAIYULAO_ACCORE_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut cfg = AccoreBridgeConfig::default();
    if let Some(ref bin) = host_bin {
        cfg.host_binary = bin.clone();
    }
    let safe_stem: String = dwg_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dwg")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(32)
        .collect();
    let sandbox_temp = tempfile::Builder::new()
        .prefix(&format!("maiyulao_accore_{safe_stem}_"))
        .tempdir()
        .map_err(|e| format!("Failed creating exclusive accore sandbox dir: {e}"))?;
    let sandbox_dir = sandbox_temp.path().to_path_buf();
    let inv = build_accore_invocation(&cfg, dwg_path, plugin_paths, commands, &sandbox_dir)
        .map_err(|e| format!("Failed staging accore invocation: {e}"))?;
    if execute_if_available && cfg.host_binary.is_file() {
        let exec = execute_accore_invocation(
            &inv,
            std::time::Duration::from_secs(cfg.timeout_secs),
        )
        .map_err(|e| format!("accore execution failed: {e}"))?;
        let out = json!({
            "mode": "executed",
            "plugin_kinds": kinds,
            "commands": commands,
            "exit_code": exec.exit_code,
            "timed_out": exec.timed_out,
            "stdout": exec.stdout,
            "stderr": exec.stderr,
            "dump_json": exec.dump_json,
        });
        drop(sandbox_temp);
        return Ok(out);
    }
    let keep_sandbox = std::env::var("MAIYULAO_KEEP_ACCORE_SANDBOX")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false);
    let sandbox_dir_str = if keep_sandbox {
        sandbox_temp.keep().display().to_string()
    } else {
        let p = sandbox_temp.path().display().to_string();
        drop(sandbox_temp);
        p
    };
    let staged = json!({
        "mode": "staged_dry_run",
        "plugin_kinds": kinds,
        "commands": commands,
        "sandbox_dir": sandbox_dir_str,
        "sandbox_retained": keep_sandbox,
        "script_path": inv.script_path.display().to_string(),
        "sandbox_dwg": inv.sandbox_dwg.display().to_string(),
        "script_preview": inv.script_contents,
        "host_binary_configured": host_bin.is_some(),
        "hint": "Set MAIYULAO_ACCORE_BIN=/path/to/accoreconsole.exe (and optional MAIYULAO_ACCORE_COMMANDS) to execute Windows .arx/.dll plugins headlessly; set MAIYULAO_KEEP_ACCORE_SANDBOX=1 to retain dry-run sandbox files on disk",
    });
    Ok(staged)
}

/// Inspect an AutoCAD `.dst` Sheet Set directly, returning its sheet tree & `ProjectGraph`.
pub fn inspect_dst_path(path: &Path) -> Result<Value, String> {
    let tree =
        read_dst_file(path).map_err(|e| format!("Failed reading .dst sheet set: {e}"))?;
    let graph = ProjectGraph::from_dst(path)
        .map_err(|e| format!("Failed building ProjectGraph from .dst: {e}"))?;
    Ok(json!({
        "ok": true,
        "format": "dst",
        "sheet_set": tree,
        "project_graph": graph,
    }))
}

/// Summarize the selected documents only. Missing targets may be outside this selection.
pub(crate) fn directory_graph_summary(graph: ProjectGraph, failed: usize) -> Value {
    json!({
        "scope": "selected_files",
        "failed_files": failed,
        "sheets_count": graph.sheets.len(),
        "contradictions_count": graph.cross_sheet_contradictions.len(),
        "dangling_callouts_count": graph.dangling_callout_refs.len(),
        "detail_links_count": graph.detail_callout_links.len(),
        "cross_sheet_contradictions": graph.cross_sheet_contradictions,
        "dangling_callout_refs": graph.dangling_callout_refs,
    })
}

/// Read the unmodified response, then append only the extra fields. Query pages
/// can contain every entity in the drawing, so never clone them for diagnostics.
/// Precomputed document-level query enrichment payload cached on [`crate::scene_ir::NormalizedScene`]
/// so paginated `cad_query` requests never re-parse large drawings after a scene-cache hit.
#[derive(Clone)]
pub struct CachedQueryEnrich {
    pub query_summary: SceneSummaryView,
    pub dynamic_blocks_json: Option<Value>,
}

impl CachedQueryEnrich {
    pub fn from_doc(doc: &CadDocument) -> Self {
        let query_summary = scene_summary(doc, None, None, Some(VerbKind::Query));
        let dyn_blocks = extract_all_dynamic_blocks(doc);
        let dynamic_blocks_json = if dyn_blocks.is_empty() {
            None
        } else {
            serde_json::to_value(&dyn_blocks).ok()
        };
        Self {
            query_summary,
            dynamic_blocks_json,
        }
    }
}

/// Enrich a `query` JSON payload directly from a scene-cached [`CachedQueryEnrich`]
/// without reloading or re-walking `CadDocument`.
pub fn enrich_query_response_from_cache(
    value: &mut Value,
    cached: &CachedQueryEnrich,
    instances: bool,
    source_file: Option<&Path>,
    pack: &RulePack,
) {
    if !value.is_object() {
        return;
    }
    let mut extra = Map::new();
    if instances {
        if let Some(ref dyn_val) = cached.dynamic_blocks_json {
            extra.insert("dynamic_blocks".into(), dyn_val.clone());
        }
    }
    if let Some(ctx_val) = build_context_applied_json(source_file, pack) {
        extra.insert("context_applied".into(), ctx_val);
    }
    let mut summary = cached.query_summary.clone();
    if let Some(arr) = value.get("missing_shx_fonts").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.trim().is_empty() && !summary.missing_shx_fonts.iter().any(|x| x == s) {
                    summary.missing_shx_fonts.push(s.to_string());
                }
            }
        }
    }
    if let Some(envelope) = diagnose_scene_ambiguities_with_pack(VerbKind::Query, &summary, pack)
        .filter(|env| !env.questions.is_empty())
    {
        if let Ok(env_val) = serde_json::to_value(&envelope) {
            extra.insert("elicitation".into(), env_val);
        }
    }
    if let Some(obj) = value.as_object_mut() {
        obj.extend(extra);
    }
}

pub fn enrich_response(
    value: &mut Value,
    verb: VerbKind,
    doc: &CadDocument,
    instances: bool,
    source_file: Option<&Path>,
    pack: &RulePack,
) {
    if !value.is_object() {
        return;
    }
    let mut extra = Map::new();
    if instances {
        attach_query_instances_dynamic_blocks(&mut extra, doc);
    }
    attach_elicitation_and_context(
        &mut extra, verb, doc, Some(value), None, source_file, pack, None,
    );
    if let Some(obj) = value.as_object_mut() {
        obj.extend(extra);
    }
}

/// Attach top-level `"dynamic_blocks"` to `query --instances` JSON when dynamic blocks exist.
/// Never touches the 15-key schema of elements inside `entities`.
pub fn attach_query_instances_dynamic_blocks(obj: &mut Map<String, Value>, doc: &CadDocument) {
    let dyn_blocks = extract_all_dynamic_blocks(doc);
    if !dyn_blocks.is_empty() {
        if let Ok(v) = serde_json::to_value(&dyn_blocks) {
            obj.insert("dynamic_blocks".into(), v);
        }
    }
}

/// Export structured block definitions (base_point, ATTDEF templates, local-space entities)
/// referenced by `query --instances` in dependency order (child blocks before parents) for
/// lossless block-level rebuild without exploding INSERTs into loose geometry (#69).
pub fn attach_query_instances_blocks(
    obj: &mut Map<String, Value>,
    doc: &CadDocument,
    referenced_names: &[String],
) {
    let blocks = extract_referenced_block_definitions(doc, referenced_names);
    obj.insert("blocks".into(), Value::Array(blocks));
}

pub fn extract_referenced_block_definitions(
    doc: &CadDocument,
    referenced_names: &[String],
) -> Vec<Value> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = Vec::with_capacity(crate::MAX_BLOCK_DEPTH + 1);
    let mut out: Vec<Value> = Vec::new();
    for raw_name in referenced_names {
        collect_block_def_postorder(doc, raw_name, 0, &mut visited, &mut stack, &mut out);
    }
    out
}

fn collect_block_def_postorder(
    doc: &CadDocument,
    raw_name: &str,
    depth: usize,
    visited: &mut HashSet<String>,
    stack: &mut Vec<String>,
    out: &mut Vec<Value>,
) {
    if cad_kernel::check_block_expand(depth, raw_name, stack)
        != cad_kernel::BlockExpandGuard::Allow
    {
        return;
    }
    let Some(br) = crate::expander::resolve_block_record(doc, raw_name) else {
        return;
    };
    let upper = br.name.to_ascii_uppercase();
    if upper == "*MODEL_SPACE"
        || upper.starts_with("*PAPER_SPACE")
        || visited.contains(&upper)
    {
        return;
    }
    stack.push(br.name.clone());

    // First recurse into nested INSERTs so child definitions precede parents in `blocks[]`.
    for &h in &br.entity_handles {
        if let Some(ent) = doc.get_entity(h) {
            if let Some(ins) = crate::expander::as_insert(ent) {
                collect_block_def_postorder(
                    doc,
                    &ins.block_name,
                    depth + 1,
                    visited,
                    stack,
                    out,
                );
            }
        }
    }

    let mut attdefs: Vec<Value> = Vec::new();
    let mut entities: Vec<Value> = Vec::new();
    let mut skipped_types: BTreeMap<String, usize> = BTreeMap::new();

    for &h in &br.entity_handles {
        let Some(ent) = doc.get_entity(h) else {
            continue;
        };
        let handle_hex = format!("{:X}", h.value());
        let layer = ent.common().layer.clone();
        match ent {
            EntityType::AttributeDefinition(a) => {
                attdefs.push(json!({
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "tag": a.tag,
                    "prompt": a.prompt,
                    "default": a.default_value,
                    "at": [a.insertion_point.x, a.insertion_point.y],
                    "height": a.height,
                    "rotation_deg": a.rotation.to_degrees().rem_euclid(360.0),
                    "invisible": a.common.invisible || a.flags.invisible,
                }));
            }
            EntityType::Line(l) => {
                entities.push(json!({
                    "type": "line",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "from": [l.start.x, l.start.y],
                    "to": [l.end.x, l.end.y],
                }));
            }
            EntityType::LwPolyline(p) => {
                let pts: Vec<[f64; 2]> = p
                    .vertices
                    .iter()
                    .map(|v| [v.location.x, v.location.y])
                    .collect();
                let mut item = json!({
                    "type": "polyline",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "points": pts,
                    "closed": p.is_closed,
                });
                if p.vertices.iter().any(|v| v.bulge.abs() > 1e-12) {
                    let bulges: Vec<f64> = p.vertices.iter().map(|v| v.bulge).collect();
                    item["bulges"] = json!(bulges);
                }
                entities.push(item);
            }
            EntityType::Polyline2D(p) => {
                let pts: Vec<[f64; 2]> = p
                    .vertices
                    .iter()
                    .map(|v| [v.location.x, v.location.y])
                    .collect();
                let mut item = json!({
                    "type": "polyline",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "points": pts,
                    "closed": p.flags.is_closed(),
                });
                if p.vertices.iter().any(|v| v.bulge.abs() > 1e-12) {
                    let bulges: Vec<f64> = p.vertices.iter().map(|v| v.bulge).collect();
                    item["bulges"] = json!(bulges);
                }
                entities.push(item);
            }
            EntityType::Circle(c) => {
                entities.push(json!({
                    "type": "circle",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "center": [c.center.x, c.center.y],
                    "radius": c.radius,
                }));
            }
            EntityType::Arc(a) => {
                entities.push(json!({
                    "type": "arc",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "center": [a.center.x, a.center.y],
                    "radius": a.radius,
                    "start_deg": a.start_angle.to_degrees().rem_euclid(360.0),
                    "end_deg": a.end_angle.to_degrees().rem_euclid(360.0),
                }));
            }
            EntityType::Point(p) => {
                entities.push(json!({
                    "type": "point",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "at": [p.location.x, p.location.y],
                }));
            }
            EntityType::Text(t) => {
                entities.push(json!({
                    "type": "text",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "at": [t.insertion_point.x, t.insertion_point.y],
                    "value": t.value,
                    "height": t.height,
                    "rotation_deg": t.rotation.to_degrees().rem_euclid(360.0),
                }));
            }
            EntityType::MText(m) => {
                entities.push(json!({
                    "type": "mtext",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "at": [m.insertion_point.x, m.insertion_point.y],
                    "value": m.value,
                    "height": m.height,
                    "width": m.rectangle_width,
                    "rotation_deg": m.rotation.to_degrees().rem_euclid(360.0),
                }));
            }
            EntityType::Ellipse(el) => {
                entities.push(json!({
                    "type": "ellipse",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "center": [el.center.x, el.center.y],
                    "major_axis": [el.major_axis.x, el.major_axis.y],
                    "ratio": el.minor_axis_ratio,
                }));
            }
            EntityType::Spline(sp) => {
                let cps: Vec<[f64; 2]> = sp
                    .control_points
                    .iter()
                    .map(|p| [p.x, p.y])
                    .collect();
                entities.push(json!({
                    "type": "spline",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "degree": sp.degree,
                    "control_points": cps,
                }));
            }
            EntityType::Wipeout(w) => {
                let mut pts: Vec<[f64; 2]> = w
                    .world_boundary_vertices()
                    .into_iter()
                    .map(|v| [v.x, v.y])
                    .collect();
                if pts.len() >= 2 {
                    let first = pts[0];
                    let last = *pts.last().unwrap();
                    if (first[0] - last[0]).abs() <= 1e-9 && (first[1] - last[1]).abs() <= 1e-9 {
                        pts.pop();
                    }
                }
                entities.push(json!({
                    "type": "wipeout",
                    "handle_hex": handle_hex,
                    "layer": layer,
                    "points": pts,
                }));
            }
            other => {
                if let Some(ins) = crate::expander::as_insert(other) {
                    let mut attribs = BTreeMap::new();
                    for a in &ins.attributes {
                        attribs.insert(a.tag.clone(), a.value.clone());
                    }
                    entities.push(json!({
                        "type": "insert",
                        "handle_hex": handle_hex,
                        "layer": layer,
                        "block": ins.block_name,
                        "at": [ins.insert_point.x, ins.insert_point.y],
                        "rotation_deg": ins.rotation.to_degrees().rem_euclid(360.0),
                        "scale_x": ins.x_scale(),
                        "scale_y": ins.y_scale(),
                        "attributes": attribs,
                    }));
                } else {
                    let name = other.as_entity().entity_type().to_string();
                    *skipped_types.entry(name).or_insert(0) += 1;
                }
            }
        }
    }

    let skipped_entity_types: Vec<String> = skipped_types.into_keys().collect();
    out.push(json!({
        "name": br.name,
        "handle": br.handle.value(),
        "handle_hex": format!("{:X}", br.handle.value()),
        "base_point": [br.base_point.x, br.base_point.y],
        "is_anonymous": br.is_anonymous(),
        "is_dynamic_block": doc.is_dynamic_block(br.handle),
        "entity_count": br.entity_handles.len(),
        "attdefs": attdefs,
        "entities": entities,
        "skipped_entity_types": skipped_entity_types,
    }));

    stack.pop();
    visited.insert(upper);
}

/// Attach `dynamic_bom_variants` (when non-empty) and `overlapping_block_duplicates_count`
/// onto a `measure` JSON payload (automatically scoping smart block count to `region_bbox`
/// via `cad_enablers::run_smart_block_count_in_area` when `--bbox` was supplied).
pub fn attach_measure_native_enrichments(obj: &mut Map<String, Value>, doc: &CadDocument) {
    let variants = group_dynamic_bom_variants(doc);
    if !variants.is_empty() {
        if let Ok(v) = serde_json::to_value(&variants) {
            obj.insert("dynamic_bom_variants".into(), v);
        }
    }
    let region_poly: Option<[[f64; 2]; 4]> = obj
        .get("region_bbox")
        .or_else(|| obj.get("bbox_filter"))
        .and_then(Value::as_array)
        .and_then(|arr| {
            if arr.len() >= 4 {
                let x0 = arr[0].as_f64()?;
                let y0 = arr[1].as_f64()?;
                let x1 = arr[2].as_f64()?;
                let y1 = arr[3].as_f64()?;
                Some([[x0, y0], [x1, y0], [x1, y1], [x0, y1]])
            } else {
                None
            }
        });
    let report = match region_poly.as_ref() {
        Some(poly) => run_smart_block_count_in_area(doc, Some(poly.as_slice())),
        None => run_smart_block_count(doc),
    };
    obj.insert(
        "overlapping_block_duplicates_count".into(),
        json!(report.overlapping_duplicates.len()),
    );
}

/// Check whether a path has the `.dst` extension (case-insensitive).
pub fn is_dst_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dst"))
}

/// Run multi-sheet `ProjectGraph` audit on a directory or `.dst` Sheet Set file.
pub fn audit_project_graph_path(path: &Path) -> Result<Value, String> {
    let graph = if path.is_dir() {
        ProjectGraph::from_directory(path)
            .map_err(|e| format!("Failed building ProjectGraph from directory: {e}"))?
    } else if is_dst_path(path) {
        ProjectGraph::from_dst(path)
            .map_err(|e| format!("Failed building ProjectGraph from .dst: {e}"))?
    } else {
        return Err(format!(
            "InvalidArgs: '{}' is neither a directory nor a .dst sheet set",
            path.display()
        ));
    };

    Ok(json!({
        "ok": true,
        "mode": "project_graph",
        "sheets_count": graph.sheets.len(),
        "failed_files_count": graph.failed_files.len(),
        "contradictions_count": graph.cross_sheet_contradictions.len(),
        "dangling_callouts_count": graph.dangling_callout_refs.len(),
        "degraded": graph.degraded,
        "degraded_reasons": graph.degraded_reasons,
        "project_graph": graph,
    }))
}

/// Extract available AEC/area metrics from an `audit` JSON object for declarative
/// `[[compliance_rules]]` evaluation in `cad_standards`.
fn extract_audit_compliance_metrics(obj: &Map<String, Value>) -> BTreeMap<String, f64> {
    let mut metrics = BTreeMap::new();
    if let Some(area) = obj.get("total_net_area_cad").and_then(Value::as_f64) {
        if area.is_finite() {
            metrics.insert("total_net_area_cad".to_string(), area);
        }
    }
    if let Some(area_m2) = obj.get("total_net_area_m2").and_then(Value::as_f64) {
        if area_m2.is_finite() {
            metrics.insert("total_net_area_m2".to_string(), area_m2);
        }
    }
    // Scan `aec` sub-object for minimum door clear width if AEC audit ran.
    if let Some(aec_obj) = obj.get("aec").and_then(Value::as_object) {
        let mut min_door_w = f64::INFINITY;
        for key in ["doors", "openings", "door_openings"] {
            if let Some(arr) = aec_obj.get(key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(w) = item
                        .get("clear_width_mm")
                        .or_else(|| item.get("width_mm"))
                        .or_else(|| item.get("width"))
                        .and_then(Value::as_f64)
                    {
                        if w.is_finite() && w > 0.0 && w < min_door_w {
                            min_door_w = w;
                        }
                    }
                }
            }
        }
        if min_door_w.is_finite() {
            metrics.insert("door_min_clear_width_mm".to_string(), min_door_w);
        }
    }
    metrics
}

/// Attach `standards_audit`, `layer_state_audit`, `lisp_probe`, `accore_plugin`,
/// `db_integrity`, and `overlapping_block_duplicates` onto an `audit` JSON object.
pub fn attach_audit_native_enrichments(
    obj: &mut Map<String, Value>,
    doc: &CadDocument,
    standards_path: Option<&str>,
    layer_state_path: Option<&str>,
    lisp_expr: Option<&str>,
) -> Result<(), String> {
    attach_audit_native_enrichments_with_plugin(
        obj,
        doc,
        None,
        standards_path,
        layer_state_path,
        lisp_expr,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn attach_audit_native_enrichments_with_plugin(
    obj: &mut Map<String, Value>,
    doc: &CadDocument,
    dwg_path: Option<&Path>,
    standards_path: Option<&str>,
    layer_state_path: Option<&str>,
    lisp_expr: Option<&str>,
    accore_plugin_path: Option<&str>,
) -> Result<(), String> {
    if let Some(sp) = standards_path.map(str::trim).filter(|s| !s.is_empty()) {
        let p = Path::new(sp);
        let is_toml = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("toml"));
        let profile = if is_toml {
            load_standards_from_toml_file(p)
                .map_err(|e| format!("Failed loading TOML standards '{}': {e}", p.display()))?
        } else {
            load_standards_from_file(p)
                .map_err(|e| format!("Failed loading CAD standards '{}': {e}", p.display()))?
        };
        let extra_metrics = extract_audit_compliance_metrics(obj);
        let report = check_document_against_standards_with_metrics(doc, &profile, &extra_metrics);
        let rep_val = serde_json::to_value(&report)
            .map_err(|e| format!("Failed serializing standards_audit: {e}"))?;
        obj.insert("standards_audit".into(), rep_val);
    }

    if let Some(lp) = layer_state_path.map(str::trim).filter(|s| !s.is_empty()) {
        let p = Path::new(lp);
        let las = read_las_file(p)
            .map_err(|e| format!("Failed reading .las layer state '{}': {e}", p.display()))?;
        let report = validate_document_against_layer_state(doc, &las);
        let rep_val = serde_json::to_value(&report)
            .map_err(|e| format!("Failed serializing layer_state_audit: {e}"))?;
        obj.insert("layer_state_audit".into(), rep_val);
    }

    if let Some(expr) = lisp_expr.map(str::trim).filter(|s| !s.is_empty()) {
        let probe_val = match eval_autolisp(doc, expr) {
            Ok(rep) => json!({
                "ok": true,
                "value": rep.value.to_json(),
                "steps_used": rep.steps_used,
            }),
            Err(err) => json!({
                "ok": false,
                "error": err.to_string(),
            }),
        };
        obj.insert("lisp_probe".into(), probe_val);
    }

    if let Some(plugin) = accore_plugin_path.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(dp) = dwg_path {
            let execute = std::env::var("MAIYULAO_ACCORE_BIN")
                .ok()
                .is_some_and(|s| !s.trim().is_empty());
            let plugin_pb = PathBuf::from(plugin);
            let mut commands: Vec<String> = std::env::var("MAIYULAO_ACCORE_COMMANDS")
                .ok()
                .map(|raw| {
                    raw.split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if commands.is_empty() {
                if let Some(stem) = plugin_pb.file_stem().and_then(|s| s.to_str()) {
                    let safe_cmd: String = stem
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                        .collect();
                    if !safe_cmd.is_empty() {
                        commands.push(safe_cmd.to_ascii_uppercase());
                    }
                }
            }
            let plugin_res = stage_or_run_accore_plugin(
                dp,
                &[plugin_pb],
                &commands,
                execute,
            )?;
            obj.insert("accore_plugin".into(), plugin_res);
        }
    }

    let db_rep = run_db_integrity_audit(doc);
    let findings_count = db_rep.findings.len();
    let top_findings: Vec<_> = db_rep.findings.into_iter().take(20).collect();
    obj.insert(
        "db_integrity".into(),
        json!({
            "is_clean": db_rep.is_clean,
            "scanned_records": db_rep.scanned_records,
            "error_count": db_rep.error_count,
            "warning_count": db_rep.warning_count,
            "unused_app_id_count": db_rep.unused_app_id_count,
            "vba_projects": db_rep.vba_projects,
            "findings_count": findings_count,
            "findings": top_findings,
        }),
    );

    let smart = run_smart_block_count(doc);
    let dup_count = smart.overlapping_duplicates.len();
    let dup_items: Vec<_> = smart.overlapping_duplicates.into_iter().take(20).collect();
    obj.insert(
        "overlapping_block_duplicates".into(),
        json!({
            "count": dup_count,
            "items": dup_items,
        }),
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_measure_priors_and_audit_domain() {
        let pack = RulePack::from_json_str(r#"{"base_unit":"mm","scale":50.0,"domain":"aec_arch"}"#)
            .expect("parse pack");
        let (u, s, from_ctx) = resolve_measure_priors(None, None, &pack);
        assert_eq!(u, Some("mm"));
        assert_eq!(s, Some(50.0));
        assert!(from_ctx);

        let (u2, s2, from_ctx2) = resolve_measure_priors(Some("m"), Some(10.0), &pack);
        assert_eq!(u2, Some("m"));
        assert_eq!(s2, Some(10.0));
        assert!(!from_ctx2);

        assert_eq!(resolve_audit_domain("core", &pack), "aec");
        assert_eq!(resolve_audit_domain("mcad", &pack), "mcad");
    }

    #[test]
    fn test_cli_mcp_flag_parity_from_bridge() {
        cad_plugin_api::verify_cli_mcp_flag_parity().expect("CLI/MCP CommandSpec parity");
    }

    #[test]
    fn question_summaries_match_full_plugin_view_for_all_verbs() {
        use acadrust::entities::Line;
        use acadrust::types::Color;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 0;
        for i in 0..13 {
            let x = 50. + f64::from(i) * 5.5;
            for (a, b, c, d) in [
                (x, 120., x, 125.), (x, 125., x + 3.5, 125.),
                (x, 122.5, x + 2.8, 122.5), (x, 120., x + 3.5, 120.),
            ] {
                let mut line = Line::from_coords(a, b, 0., c, d, 0.);
                line.common.color = Color::from_index(1 + i % 2);
                doc.add_entity(EntityType::Line(line)).unwrap();
            }
        }
        let primary = json!({"missing_shx_fonts":["unavailable.shx"],
            "frames":[{"bbox":[0,0,10,10]}, {"bbox":[12,0,22,10]}]});
        let pack = RulePack::default();
        let full = build_scene_summary_view(&doc, Some(&primary), None);
        assert_eq!(full.stroke_cluster_count, 1);
        assert_eq!(full.zero_layer_style_histogram.len(), 2);
        assert!(!full.domain_scores.is_empty());
        for verb in [VerbKind::Inspect, VerbKind::Query, VerbKind::Measure, VerbKind::Render,
                     VerbKind::Audit, VerbKind::Diff, VerbKind::Annotate] {
            let view = scene_summary(&doc, Some(&primary), None, Some(verb));
            assert_eq!(view.stroke_cluster_count, 0);
            if matches!(verb, VerbKind::Measure | VerbKind::Audit) {
                assert_eq!(view.gap_histogram, full.gap_histogram);
                assert_eq!(view.domain_scores, full.domain_scores);
            } else {
                assert!(view.gap_histogram.is_empty() && view.domain_scores.is_empty());
            }
            let expected = diagnose_scene_ambiguities_with_pack(verb, &full, &pack);
            assert!(expected.is_some(), "{verb:?}");
            assert_eq!(evaluate_elicitation(verb, &doc, Some(&primary), None, &pack),
                       expected, "{verb:?}");
        }
    }

    #[test]
    fn gap_buckets_keep_physical_size_and_reject_unverified_hints() {
        use acadrust::entities::Line;
        for code in (1..=24).chain([0, -1, 25]) {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = code;
            let factor = crate::DrawingScaleContext::insunits_scale_to_mm(code);
            let scale = factor.unwrap_or(1.);
            for (a, b) in [(-3000., 0.), (0.8, 3000.), (3900., 8000.)] {
                let line = Line::from_coords(a / scale, 0., 0., b / scale, 0., 0.);
                doc.add_entity(EntityType::Line(line)).unwrap();
            }
            let primary = serde_json::json!({"calibrated_scale":{"inferred_unit":"mm"}});
            let view = build_scene_summary_view(&doc, Some(&primary), None);
            let gaps: Vec<_> = view.gap_histogram.iter().map(|b| (b.gap_min, b.count)).collect();
            if factor.is_some() {
                assert_eq!(gaps, [(0.05, 1), (600., 1)], "unit {code}");
            } else {
                assert!(gaps.is_empty(), "unit {code}");
            }
        }
    }

    #[test]
    fn test_p1_v7_bridge_real_layer0_ratios_gap_histogram_and_dim_stats() {
        use acadrust::entities::{Dimension, DimensionAligned, Line, Text};
        use acadrust::types::{Color, LineWeight, Vector3};

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm

        // 1. Layer 0 white thick (0.35mm) parallel double-line walls (200mm spacing) with 900mm doorway gap
        for (x0, y0, x1, y1) in [
            (0.0, 0.0, 2000.0, 0.0),
            (0.0, 200.0, 2000.0, 200.0),
            (2900.0, 0.0, 5000.0, 0.0),
            (2900.0, 200.0, 5000.0, 200.0),
            (0.0, 3000.0, 5000.0, 3000.0),
            (0.0, 3200.0, 5000.0, 3200.0),
        ] {
            let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            l.common.layer = "0".into();
            l.common.color = Color::from_index(7);
            l.common.line_weight = LineWeight::W0_35;
            l.common.linetype = "CONTINUOUS".into();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }
        // Plus a micro-gap of 1.2mm on layer 0
        for (x0, y0, x1, y1) in [
            (100.0, 1000.0, 500.0, 1000.0),
            (501.2, 1000.0, 900.0, 1000.0),
        ] {
            let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            l.common.layer = "0".into();
            l.common.color = Color::from_index(7);
            l.common.line_weight = LineWeight::W0_35;
            l.common.linetype = "CONTINUOUS".into();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }

        // 2. Layer 0 red dashed long spanning lines (axis lines)
        for y in [500.0, 1500.0, 2500.0] {
            let mut l = Line::from_coords(-200.0, y, 0.0, 5200.0, y, 0.0);
            l.common.layer = "0".into();
            l.common.color = Color::from_index(1);
            l.common.line_weight = LineWeight::W0_15;
            l.common.linetype = "CENTER".into();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }

        // 3. Text to establish median text height (200mm)
        let mut t = Text::default();
        t.value = "ROOM A".into();
        t.height = 200.0;
        t.insertion_point = Vector3::new(1000.0, 1500.0, 0.0);
        doc.add_entity(EntityType::Text(t)).unwrap();

        // 4. Untoleranced aligned dimension (1000mm)
        let mut da = DimensionAligned::default();
        da.base.definition_point = Vector3::new(1000.0, 0.0, 0.0);
        da.first_point = Vector3::new(0.0, 0.0, 0.0);
        da.second_point = Vector3::new(1000.0, 0.0, 0.0);
        da.base.actual_measurement = 1000.0;
        da.base.text = "1000".into();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(da)))).unwrap();

        let view = build_scene_summary_view(&doc, None, None);

        // Verify real parallel_pair_ratio on white thick cluster (no longer hardcoded 0.0!)
        let white_cluster = view
            .zero_layer_style_histogram
            .iter()
            .find(|c| c.aci_color == 7)
            .expect("white layer-0 cluster");
        assert!(
            white_cluster.parallel_pair_ratio >= 0.70,
            "expected white wall parallel_pair_ratio >= 0.70, got {}",
            white_cluster.parallel_pair_ratio
        );

        // Verify real long_line_ratio on red CENTER cluster (no longer hardcoded 0.0!)
        let red_cluster = view
            .zero_layer_style_histogram
            .iter()
            .find(|c| c.aci_color == 1)
            .expect("red layer-0 cluster");
        assert!(
            red_cluster.long_line_ratio >= 0.90,
            "expected red axis long_line_ratio >= 0.90, got {}",
            red_cluster.long_line_ratio
        );

        // Verify real gap_histogram has BOTH micro-gap (0.05..=2.5) and doorway gap (600..=1500)!
        assert!(
            view.gap_histogram.iter().any(|b| b.gap_max <= 2.5 && b.count >= 1),
            "expected micro-gap bucket in gap_histogram: {:?}",
            view.gap_histogram
        );
        assert!(
            view.gap_histogram.iter().any(|b| b.gap_min >= 600.0 && b.count >= 1),
            "expected doorway-gap bucket in gap_histogram: {:?}",
            view.gap_histogram
        );

        // Verify real CalibratedDimStats (no longer hardcoded None / false!)
        assert!(
            view.calibrating_dim_stats.has_untoleranced_dims,
            "expected has_untoleranced_dims == true"
        );
        assert!(
            view.calibrating_dim_stats
                .median_dim_ratio
                .map(|r| (r - 1.0).abs() < 1e-3)
                .unwrap_or(false),
            "expected median_dim_ratio ~= 1.0, got {:?}",
            view.calibrating_dim_stats.median_dim_ratio
        );
    }

    #[test]
    fn test_p1_rulepack_titleblock_aliases_and_semantic_layers_live_wiring() {
        let pack = RulePack::from_json_str(
            r#"{
                "titleblock_aliases": {
                    "drawing_no": ["卷册检索号", "ARCHIVE CODE"]
                },
                "semantic_layers": {
                    "wall": [{"layer": "0", "aci_color": 7, "min_lineweight_mm": 0.30}]
                }
            }"#,
        )
        .expect("parse custom rulepack");

        // Outside scope: unrecognized custom label returns None
        assert!(crate::domains::titleblock::match_canonical_tb_label("卷册检索号").is_none());
        assert!(resolve_active_semantic_layer("0", Some(7), Some(0.35), Some("CONTINUOUS"), None).is_none());

        // Inside active RulePack scope: BOTH titleblock_aliases and semantic_layers resolve live!
        with_active_rule_pack(&pack, || {
            assert_eq!(
                crate::domains::titleblock::match_canonical_tb_label("卷册检索号"),
                Some(("DRAWING NO", false))
            );
            assert_eq!(
                crate::domains::titleblock::match_canonical_tb_label("Archive Code:"),
                Some(("DRAWING NO", false))
            );
            assert_eq!(
                resolve_active_semantic_layer("0", Some(7), Some(0.35), Some("CONTINUOUS"), None).as_deref(),
                Some("wall")
            );
            assert!(
                resolve_active_semantic_layer("0", Some(7), Some(0.13), Some("CONTINUOUS"), None).is_none()
            );
        });

        // After scope drops: cleanly restored to None
        assert!(crate::domains::titleblock::match_canonical_tb_label("卷册检索号").is_none());
    }

    #[test]
    fn test_p1_domain_analyzers_and_diesel_field_decode_ctx_wiring() {
        use acadrust::entities::Text;
        use acadrust::objects::{Dictionary, Field, ObjectType};
        use acadrust::types::Vector3;

        // 1. Verify DomainAnalyzer registry scores AEC vs MCAD scenes cleanly
        let reg = crate::domains::default_domain_analyzer_registry();
        assert_eq!(reg.len(), 3);
        let mut aec_view = SceneSummaryView::default();
        aec_view.custom_classes.push("TCH_WALL".into());
        aec_view.layer_distribution.insert("A-WALL".into(), 120);
        let scores = reg.score_all(&aec_view);
        assert!(scores["aec"] >= 0.80, "expected high AEC score: {scores:?}");
        let mut elicit = cad_plugin_api::ElicitationCollector::new(VerbKind::Audit);
        let aec_out = reg
            .analyze_domain("aec", &aec_view, &RulePack::default(), &mut elicit)
            .expect("aec analyzer output");
        assert_eq!(aec_out["domain"], "aec");

        // 2. Verify DIESEL AcDbField overrides stale "####" cache inside DocDecodeCtx::from_doc
        let mut doc = CadDocument::new();
        let mut txt = Text::default();
        txt.value = "####".into();
        txt.height = 5.0;
        txt.insertion_point = Vector3::new(10.0, 20.0, 0.0);
        let txt_h = doc.add_entity(EntityType::Text(txt)).unwrap();

        let field_h = doc.allocate_handle();
        let xdict_h = doc.allocate_handle();

        let mut field = Field::default();
        field.handle = field_h;
        field.owner = xdict_h;
        field.evaluator_id = "AcDiesel".into();
        field.code = r#"%<\AcDiesel $(upper,"pump room")>%"#.into();
        field.value_string = "####".into();
        doc.objects
            .insert(field_h, ObjectType::Field(Box::new(field)));

        let mut xdict = Dictionary::new();
        xdict.handle = xdict_h;
        xdict.owner = txt_h;
        xdict.entries.push(("ACAD_FIELD".into(), field_h));
        doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));

        if let Some(EntityType::Text(t)) = doc.get_entity_mut(txt_h) {
            t.common.xdictionary_handle = Some(xdict_h);
        }

        let ctx = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
        let resolved = ctx.resolve_entity_field_text(&doc, Some(xdict_h), "");
        assert_eq!(
            resolved.as_deref(),
            Some("PUMP ROOM"),
            "DIESEL field must evaluate live and override stale #### cache"
        );
    }

    #[test]
    fn test_p2_all_six_newly_wired_plugin_capabilities() {
        use acadrust::entities::{
            AttributeEntity, Insert, Underlay, UnderlayType, UnknownEntity,
        };
        use acadrust::types::Vector3;

        let mut doc = CadDocument::new();

        // 1. CustomObjectEnabler (Civil3D AECC_TIN_SURFACE + TArch TCH_WALL)
        let mut u_civil = UnknownEntity::new("AECC_TIN_SURFACE");
        u_civil.common.layer = "C-TOPO".into();
        doc.add_entity(EntityType::Unknown(u_civil)).unwrap();
        let mut u_tarch = UnknownEntity::new("TCH_WALL");
        u_tarch.common.layer = "WALL".into();
        doc.add_entity(EntityType::Unknown(u_tarch)).unwrap();

        // 2. Underlay (PDFUNDERLAY)
        let mut pdf_u = Underlay::new(UnderlayType::Pdf);
        pdf_u.common.layer = "PDF-BG".into();
        doc.add_entity(EntityType::Underlay(pdf_u)).unwrap();

        // 3. Embedded .las LayerState via apply_las_layer_state_to_doc
        let las_path = std::env::temp_dir().join(format!(
            "maiyulao_p2_plugin_test_{}.las",
            std::process::id()
        ));
        let las_content = "AcDbLayerState\n1\nMY_STATE\n301\nTest\n91\n1\n90\n1\n8\n0\n90\n0\n62\n7\n6\nContinuous\n370\n-3\n";
        std::fs::write(&las_path, las_content).unwrap();
        let (_lh, _restored) = apply_las_layer_state_to_doc(&mut doc, &las_path).unwrap();
        let _ = std::fs::remove_file(&las_path);

        // Verify attach_inspect_native_enrichments wires enablers + underlays_and_gis + layer_states
        let mut obj = Map::new();
        attach_inspect_native_enrichments(&mut obj, &doc, 10, None);
        assert_eq!(
            obj["custom_object_enablers"]["matched_total"].as_u64(),
            Some(2),
            "default_enabler_registry must decode both Civil3D and TArch entities"
        );
        assert_eq!(
            obj["custom_object_enablers"]["by_enabler"]["enabler-civil3d"].as_u64(),
            Some(1)
        );
        assert_eq!(
            obj["custom_object_enablers"]["by_enabler"]["enabler-tarch"].as_u64(),
            Some(1)
        );
        assert_eq!(
            obj["underlays_and_gis"]["underlays"].as_array().map(|a| a.len()),
            Some(1),
            "extract_underlays_and_gis must surface PDFUNDERLAY"
        );
        assert!(
            obj.get("layer_states")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "extract_document_layer_states must surface imported .las state"
        );

        // 4. Region-scoped smart block count via attach_measure_native_enrichments
        let mut m_obj = Map::new();
        m_obj.insert("region_bbox".into(), json!([0.0, 0.0, 100.0, 100.0]));
        attach_measure_native_enrichments(&mut m_obj, &doc);
        assert!(m_obj.contains_key("overlapping_block_duplicates_count"));

        // 5. Legacy multiline ATTRIB stitching in scene_ir::visit_insert
        let mut ins = Insert::new("ML_BLK", Vector3::ZERO);
        let mut a1 = AttributeEntity::new("NOTE_001".to_string(), "LINE_ONE".to_string());
        a1.common.handle = doc.allocate_handle();
        let mut a2 = AttributeEntity::new("NOTE_002".to_string(), "LINE_TWO".to_string());
        a2.common.handle = doc.allocate_handle();
        ins.attributes.push(a1);
        ins.attributes.push(a2);
        let merged = cad_enablers::merge_legacy_multiline_attribs(&ins.attributes, &doc);
        assert_eq!(merged.get("NOTE").map(String::as_str), Some("LINE_ONE\nLINE_TWO"));

        // 6. Headless accoreconsole plugin bridge dry-run staging
        let dwg_tmp = std::env::temp_dir().join(format!(
            "maiyulao_p2_accore_{}.dxf",
            std::process::id()
        ));
        std::fs::write(&dwg_tmp, "0\nEOF\n").unwrap();
        let staged = stage_or_run_accore_plugin(
            &dwg_tmp,
            &[PathBuf::from("MyAudit.arx")],
            &["MYAUDIT".to_string()],
            false,
        )
        .expect("accore dry-run stage");
        let _ = std::fs::remove_file(&dwg_tmp);
        if let Some(sb) = staged["sandbox_dir"].as_str() {
            let _ = std::fs::remove_dir_all(sb);
        }
        assert_eq!(staged["mode"], "staged_dry_run");
        assert_eq!(staged["plugin_kinds"], json!(["ObjectArx"]));
    }
}
