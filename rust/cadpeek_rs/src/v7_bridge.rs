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
    document_anno_all_visible, document_annotation_scale, evaluate_document_fields,
    extract_all_dynamic_blocks, group_dynamic_bom_variants, inspect_vertical_classes,
    list_document_scales, run_db_integrity_audit, run_smart_block_count,
};
use cad_plugin_api::{
    diagnose_scene_ambiguities_with_pack, discover_context_for_drawing,
    save_or_merge_context_toml, AnonymousBlockStat, CalibratedDimStats, ElicitationEnvelope,
    FrameSummaryBrief, RulePack, SceneSummaryView, VerbKind, ZeroLayerStyleCluster,
};
use cad_sidecar::{detect_exploded_stroke_text, eval_autolisp, ProjectGraph, StrokeOcrConfig};
use cad_standards::{
    check_document_against_standards_with_metrics, load_standards_from_file,
    load_standards_from_toml_file, read_dst_file, read_las_file,
    validate_document_against_layer_state,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Resolve effective [`RulePack`] for a target drawing or directory:
/// 1. Auto-discover `<dir>/.maiyulao-context.toml` walking upward via `discover_context_for_drawing`.
/// 2. If `context_arg` is provided, parse inline JSON (`{...}`) or `.toml`/`.json` file path and merge.
/// 3. If `save_context == true`, atomically merge & persist `pack.context` into `<target_dir>/.maiyulao-context.toml`.
pub fn resolve_rule_pack(
    target_path: &Path,
    context_arg: Option<&str>,
    save_context: bool,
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

    if save_context {
        let target_dir = if target_path.is_dir() {
            target_path
        } else {
            target_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
        };
        let saved_path = save_or_merge_context_toml(target_dir, &pack.context)?;
        source_file = Some(saved_path);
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

/// Build a compact `"context_applied"` JSON object whenever `pack.context` is non-empty.
pub fn build_context_applied_json(source_file: Option<&Path>, pack: &RulePack) -> Option<Value> {
    if pack.context.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    if let Some(p) = source_file {
        obj.insert("source_file".into(), json!(p.display().to_string()));
    }
    if let Ok(ctx_val) = serde_json::to_value(&pack.context) {
        obj.insert("context".into(), ctx_val);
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
            EntityType::Insert(ins) => push_pt(ins.insert_point.x, ins.insert_point.y),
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

/// Build a read-only [`SceneSummaryView`] from a loaded [`CadDocument`] plus optional
/// primary verb JSON output and frame summaries for epistemic ambiguity evaluation.
pub fn build_scene_summary_view(
    doc: &CadDocument,
    primary_json: Option<&Value>,
    frames_brief_opt: Option<Vec<FrameSummaryBrief>>,
) -> SceneSummaryView {
    let sheet_bbox = primary_json
        .and_then(extract_bbox_from_value)
        .or_else(|| compute_doc_quick_bbox(doc));

    let insunits = doc.header.insertion_units;
    let mut layer_distribution: BTreeMap<String, usize> = BTreeMap::new();
    let mut text_heights: Vec<f64> = Vec::new();
    let mut zero_style_counts: BTreeMap<(i16, i32, String), usize> = BTreeMap::new();
    let mut anonymous_block_frequency: BTreeMap<String, AnonymousBlockStat> = BTreeMap::new();
    let mut text_count = 0usize;
    let mut dim_count = 0usize;
    let mut has_general_tolerance_note = false;
    let mut has_seismic_grade_note = false;
    let mut has_concrete_grade_note = false;

    let mut check_note_text = |raw: &str| {
        let up = raw.to_ascii_uppercase();
        if up.contains("GB/T 1804") || up.contains("GBT1804") || up.contains("ISO 2768") {
            has_general_tolerance_note = true;
        }
        if crate::domains::aec::is_seismic_grade_note(raw) {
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

    for ent in doc.model_space_entities() {
        let common = ent.common();
        let layer_name = if common.layer.is_empty() {
            "0".to_string()
        } else {
            common.layer.clone()
        };
        *layer_distribution.entry(layer_name.clone()).or_insert(0) += 1;

        if layer_name == "0" {
            let aci = common.color.approximate_index();
            let lw_mm = common.line_weight.millimeters().unwrap_or(0.25);
            let lw_bucket_100 = (lw_mm * 100.0).round() as i32;
            let lt = if common.linetype.is_empty() {
                "BYLAYER".to_string()
            } else {
                common.linetype.to_ascii_uppercase()
            };
            *zero_style_counts.entry((aci, lw_bucket_100, lt)).or_insert(0) += 1;
        }

        match ent {
            EntityType::Text(t) => {
                if !t.value.trim().is_empty() {
                    text_count += 1;
                    check_note_text(&t.value);
                }
                if t.height.is_finite() && t.height > 1e-6 && t.height < 1e7 {
                    text_heights.push(t.height);
                }
            }
            EntityType::MText(m) => {
                if !m.value.trim().is_empty() {
                    text_count += 1;
                    check_note_text(&m.value);
                }
                if m.height.is_finite() && m.height > 1e-6 && m.height < 1e7 {
                    text_heights.push(m.height);
                }
            }
            EntityType::AttributeEntity(a) => {
                if !a.value.trim().is_empty() {
                    text_count += 1;
                    check_note_text(&a.value);
                }
                if a.height.is_finite() && a.height > 1e-6 && a.height < 1e7 {
                    text_heights.push(a.height);
                }
            }
            EntityType::Dimension(_) => {
                dim_count += 1;
            }
            EntityType::Insert(ins) => {
                for att in &ins.attributes {
                    if !att.flags.invisible && !att.value.trim().is_empty() {
                        text_count += 1;
                        check_note_text(&att.value);
                        if att.height.is_finite() && att.height > 1e-6 && att.height < 1e7 {
                            text_heights.push(att.height);
                        }
                    }
                }
                let bn_up = ins.block_name.to_ascii_uppercase();
                if bn_up.starts_with("A$C") || bn_up.starts_with("*U") {
                    let entry = anonymous_block_frequency
                        .entry(ins.block_name.clone())
                        .or_default();
                    entry.count += 1;
                }
            }
            _ => {}
        }
    }

    let median_text_height = if !text_heights.is_empty() {
        text_heights.sort_by(|a, b| a.total_cmp(b));
        Some(text_heights[text_heights.len() / 2])
    } else {
        None
    };

    let mut zero_layer_style_histogram: Vec<ZeroLayerStyleCluster> = zero_style_counts
        .into_iter()
        .map(|((aci_color, lw_100, linetype), entity_count)| ZeroLayerStyleCluster {
            aci_color,
            lineweight_bucket_mm: (lw_100 as f64) / 100.0,
            linetype,
            entity_count,
            parallel_pair_ratio: 0.0,
            long_line_ratio: 0.0,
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
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if status.eq_ignore_ascii_case("blocked")
                    || status.eq_ignore_ascii_case("missing")
                    || status.eq_ignore_ascii_case("sandbox_blocked")
                {
                    if let Some(name) = item
                        .get("name")
                        .or_else(|| item.get("path"))
                        .and_then(Value::as_str)
                    {
                        blocked_xrefs.push(name.to_string());
                    }
                }
            }
        }
        if let Some(arr) = root.get("dim_anomalies").and_then(Value::as_array) {
            overridden_dims = arr.len();
        }
        if let Some(unit_name) = root
            .get("calibrated_scale")
            .and_then(|v| v.get("inferred_unit"))
            .and_then(Value::as_str)
        {
            if !unit_name.is_empty() && !unit_name.eq_ignore_ascii_case("unitless") {
                calibrated_unit_hint = Some(unit_name.to_string());
            }
        }
    }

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

    let stroke_cluster_count = if text_count <= 3 {
        let diag = detect_exploded_stroke_text(doc, &StrokeOcrConfig::default());
        if diag.exploded_stroke_text_detected {
            diag.candidate_text_rois.len()
        } else {
            0
        }
    } else {
        0
    };

    let custom_classes: Vec<String> = doc
        .classes
        .iter()
        .map(|c| c.dxf_name.clone())
        .filter(|name| {
            let up = name.to_ascii_uppercase();
            up.starts_with("TCH_")
                || up.starts_with("AEC_")
                || up.starts_with("AECC_")
                || up.contains("PROXY")
        })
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

    SceneSummaryView {
        sheet_bbox,
        insunits,
        calibrating_dim_stats: CalibratedDimStats {
            total_dims: dim_count,
            overridden_dims,
            median_dim_ratio: None,
            calibrated_unit_hint,
            has_untoleranced_dims: false,
            has_general_tolerance_note,
            has_seismic_grade_note,
            has_concrete_grade_note,
        },
        median_text_height,
        layer_distribution,
        zero_layer_style_histogram,
        gap_histogram: Vec::new(),
        anonymous_block_frequency,
        missing_shx_fonts,
        blocked_xrefs,
        missing_underlays: Vec::new(),
        dwg_codepage,
        r14_high_byte_suspicion: false,
        detected_frame_count,
        frames_brief,
        headerless_titleblock_cells: Vec::new(),
        text_count,
        stroke_cluster_count,
        domain_scores: BTreeMap::new(),
        custom_classes,
    }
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
    let summary = build_scene_summary_view(doc, primary_json, frames_brief);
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

/// Attach compact native AutoCAD enabler & stroke-OCR enrichments onto an `inspect`
/// JSON object, respecting optional `--fields` projection.
pub fn attach_inspect_native_enrichments(
    ins_obj: &mut Map<String, Value>,
    doc: &CadDocument,
    texts_total: usize,
    fields_filter: Option<&HashSet<String>>,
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
        let eval_fields = evaluate_document_fields(doc, None);
        if !eval_fields.is_empty() {
            if let Ok(v) = serde_json::to_value(&eval_fields) {
                ins_obj.insert("evaluated_fields".into(), v);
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
            if let Ok(v) = serde_json::to_value(&diag) {
                ins_obj.insert("exploded_stroke_text".into(), v);
            }
        }
    }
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

/// Gracefully attach a compact `"project_graph"` summary to a directory-mode `inspect` JSON payload.
pub fn attach_directory_project_graph(val: &mut Value, dir_path: &Path) {
    if let Ok(graph) = ProjectGraph::from_directory(dir_path) {
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "project_graph".into(),
                json!({
                    "sheets_count": graph.sheets.len(),
                    "contradictions_count": graph.cross_sheet_contradictions.len(),
                    "dangling_callouts_count": graph.dangling_callout_refs.len(),
                    "detail_links_count": graph.detail_callout_links.len(),
                    "cross_sheet_contradictions": graph.cross_sheet_contradictions,
                    "dangling_callout_refs": graph.dangling_callout_refs,
                }),
            );
        }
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

/// Attach `dynamic_bom_variants` (when non-empty) and `overlapping_block_duplicates_count`
/// onto a `measure` JSON payload.
pub fn attach_measure_native_enrichments(obj: &mut Map<String, Value>, doc: &CadDocument) {
    let variants = group_dynamic_bom_variants(doc);
    if !variants.is_empty() {
        if let Ok(v) = serde_json::to_value(&variants) {
            obj.insert("dynamic_bom_variants".into(), v);
        }
    }
    let dup_count = run_smart_block_count(doc).overlapping_duplicates.len();
    obj.insert("overlapping_block_duplicates_count".into(), json!(dup_count));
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
        "contradictions_count": graph.cross_sheet_contradictions.len(),
        "dangling_callouts_count": graph.dangling_callout_refs.len(),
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

/// Attach `standards_audit`, `layer_state_audit`, `lisp_probe`, `db_integrity`,
/// and `overlapping_block_duplicates` onto an `audit` JSON object.
pub fn attach_audit_native_enrichments(
    obj: &mut Map<String, Value>,
    doc: &CadDocument,
    standards_path: Option<&str>,
    layer_state_path: Option<&str>,
    lisp_expr: Option<&str>,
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
}
