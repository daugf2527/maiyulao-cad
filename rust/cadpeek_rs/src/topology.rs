//! Pure-Rust geometric topology, multi-frame detection, engineering audit, and revision diff.
//!
//! Powered by:
//! - `rstar 0.14` R*-tree spatial index (leader→entity binding, 3-tier diff matching)
//! - Planar half-edge minimal-cycle face extractor + `i_overlay 9.3` exact integer-snapped
//!   boolean polygon overlay (NO 8,000-segment Shapely cap!)
//! - `krilla 0.8` + `tiny-skia 0.12` for batch frame exports and redline diff PDFs/JPEGs

use crate::pdf_export::{export_diff_redline_pdf, export_pdf_frames};
use crate::doc_loader::load_cached_doc;
use crate::render::{render_file_ex, render_file_with_revclouds};
use crate::scene_ir::{OwnLineweight, OwnProperties};
use crate::{
    build_layer_states, compute_block_bboxes, detect_ucs_deg, dxftype_name,
    entity_bbox_rotated, entity_bbox_rotated_indexed_with_layers, entity_is_visible, resolve_active_layout, rot_xy,
};
use acadrust::{CadDocument, EntityType};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, RTreeObject, AABB};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::{PI, TAU};
use std::hash::Hash;
use std::path::Path;

// ===========================================================================
// 1. MULTI-FRAME SHEET DETECTION (`frames`)
// ===========================================================================
#[derive(Serialize, Clone)]
pub struct DetectedFrame {
    pub index: usize,
    pub bbox: [f64; 4],
    pub width: f64,
    pub height: f64,
    pub aspect: f64,
    pub source: String,
    pub layer: String,
    pub title: String,
    pub jpg_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jpg_error: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct FramesOutcome {
    pub ok: bool,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub frame_count: usize,
    pub frames: Vec<DetectedFrame>,
    pub pdf_path: Option<String>,
    #[serde(default)]
    pub frames_truncated: bool,
    #[serde(default)]
    pub total_frames_detected: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frame_review_candidates: Vec<crate::batch_frames::FrameReviewCandidate>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
}

#[allow(clippy::too_many_arguments)]
pub fn frames_impl(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    export_dir: Option<&str>,
    export_pdf_path: Option<&str>,
    theme_str: &str,
    max_px: u32,
    max_kb: usize,
) -> Result<FramesOutcome, String> {
    let detected = crate::batch_frames::detect_frames_rs(path_str, layout_arg, auto_rotate)?;
    let mut frames_out = Vec::with_capacity(detected.frames.len());
    let mut pdf_frame_args: Vec<(String, (f64, f64, f64, f64))> = Vec::new();
    let mut degradation = detected.degradation.clone();

    for f in &detected.frames {
        let bb = (f.bbox[0], f.bbox[1], f.bbox[2], f.bbox[3]);
        let title = f
            .drawing_title
            .clone()
            .or_else(|| f.drawing_no.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Frame_{}", f.index));
        let mut jpg_path = None;
        let mut jpg_error = None;
        if let Some(dir) = export_dir {
            let p = Path::new(dir).join(format!("frame_{:02}.jpg", f.index));
            let p_str = p.to_string_lossy().into_owned();
            match render_file_ex(
                path_str,
                &p_str,
                layout_arg,
                auto_rotate,
                theme_str,
                Some(bb),
                max_px,
                max_kb,
                None,
                None,
                false,
            ) {
                Ok(_) => jpg_path = Some(p_str),
                Err(err) => {
                    degradation.push(format!("frame_{}_jpg_export_failed({err})", f.index));
                    jpg_error = Some(err);
                }
            }
        }
        pdf_frame_args.push((title.clone(), bb));
        frames_out.push(DetectedFrame {
            index: f.index,
            bbox: f.bbox,
            width: f.width,
            height: f.height,
            aspect: f.aspect_ratio,
            source: f.source.clone(),
            layer: f.layer.clone(),
            title,
            jpg_path,
            jpg_error,
        });
    }

    let mut pdf_out = None;
    if let Some(pdf_p) = export_pdf_path {
        if !pdf_frame_args.is_empty() {
            export_pdf_frames(
                path_str,
                pdf_p,
                layout_arg,
                auto_rotate,
                theme_str,
                &pdf_frame_args,
                None,
                None,
            )?;
            pdf_out = Some(pdf_p.to_string());
        }
    }

    Ok(FramesOutcome {
        ok: true,
        active_layout: detected.active_layout,
        ucs_deg: detected.ucs_deg,
        frame_count: frames_out.len(),
        frames: frames_out,
        pdf_path: pdf_out,
        frames_truncated: detected.frames_truncated,
        total_frames_detected: detected.total_frames_detected,
        frame_review_candidates: detected.frame_review_candidates,
        degradation,
    })
}

// ===========================================================================
// 2. PURE-RUST AUDIT ENGINE (`audit`: dims + rstar leader binding + i_overlay topology)
// ===========================================================================
pub use crate::dim_audit::{DimAnchorAnomaly, DimChainAnomaly, DimChainInterval};

#[derive(Serialize, Clone)]
pub struct DimAnomaly {
    pub handle: String,
    pub layer: String,
    pub x: f64,
    pub y: f64,
    pub shown: String,
    pub override_text: String,
    pub measured_cad: f64,
    pub parsed_shown: Option<f64>,
    pub ratio: Option<f64>,
    pub kind: String,
    pub severity: &'static str,
    pub anomaly_class: &'static str,
}

#[derive(Serialize, Clone)]
pub struct LeaderBinding {
    pub leader_type: &'static str,
    pub tip: [f64; 2],
    pub text: String,
    pub target_handle: Option<String>,
    pub target_type: Option<String>,
    pub target_layer: Option<String>,
    pub target_distance: Option<f64>,
}

#[derive(Serialize, Clone)]
pub struct TopologyLoop {
    pub index: usize,
    pub source: &'static str,
    pub layer: String,
    pub area_cad: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_mm_unit: Option<f64>,
    #[serde(default)]
    pub area_m2: Option<f64>,
    pub bbox: [f64; 4],
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_source: Option<&'static str>,
}

#[derive(Serialize, Clone)]
pub struct AreaCheckItem {
    pub text: String,
    pub claimed_m2: f64,
    pub matched_loop_area_m2: Option<f64>,
    pub rel_diff_pct: Option<f64>,
    pub status: &'static str,
}

#[derive(Serialize, Clone)]
pub struct ScaleCluster {
    pub scale: f64,
    pub count: usize,
    pub is_primary: bool,
}

#[derive(Serialize, Clone)]
pub struct AuditOutcome {
    pub ok: bool,
    pub active_layout: String,
    #[serde(default)]
    pub layout_selection_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_layout_per_tilemode: Option<String>,
    #[serde(default)]
    pub units_source: String,
    pub ucs_deg: f64,
    pub total_dims: usize,
    pub inferred_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inferred_scale_unavailable_reason: Option<String>,
    pub scale_clusters: Vec<ScaleCluster>,
    pub dim_anomalies: Vec<DimAnomaly>,
    #[serde(default)]
    pub dim_anchor_anomalies: Vec<DimAnchorAnomaly>,
    #[serde(default)]
    pub dim_anchor_anomalies_total: usize,
    #[serde(default)]
    pub dim_anchor_anomalies_truncated: bool,
    #[serde(default)]
    pub dim_chain_anomalies: Vec<DimChainAnomaly>,
    #[serde(default)]
    pub dim_chain_anomalies_total: usize,
    #[serde(default)]
    pub dim_chain_anomalies_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schematic_dim_notes: Vec<DimAnomaly>,
    #[serde(default)]
    pub schematic_dim_notes_count: usize,
    #[serde(default)]
    pub drawing_regime: &'static str,
    pub leader_bindings: Vec<LeaderBinding>,
    pub open_segments_processed: usize,
    pub stitched_open_cycles: usize,
    pub closed_loops_count: usize,
    pub clustered_loop_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touching_hole_candidate_count: Option<std::num::NonZeroUsize>,
    pub overlay_shapes_count: usize,
    pub total_net_area_cad: Option<f64>,
    pub net_area_error: crate::scene_ir::NetAreaError,
    pub total_gross_area_cad: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_cad_lower_bound: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_gross_area_cad_lower_bound: Option<f64>,
    #[serde(default)]
    pub loops_incomplete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_block_names: Vec<String>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_work_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_work_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_elapsed_ms: Option<u64>,
    #[serde(default)]
    pub area_certainty: crate::scene_ir::AreaCertainty,
    #[serde(default)]
    pub excluded_nonplot_layers: Vec<crate::scene_ir::ExcludedNonplotLayer>,
    pub top_loops: Vec<TopologyLoop>,
    pub area_checks: Vec<AreaCheckItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_checks_unavailable_reason: Option<&'static str>,
    #[serde(default)]
    pub leaders_total: usize,
    #[serde(default)]
    pub leaders_truncated: bool,
    #[serde(default)]
    pub loops_total: usize,
    #[serde(default)]
    pub loops_truncated: bool,
    #[serde(default)]
    pub area_checks_truncated: bool,
    #[serde(default)]
    pub noding_skipped: bool,
    #[serde(default)]
    pub insunits: i16,
    #[serde(default)]
    pub insunits_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<crate::UnitMismatchWarning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_space_breakdown: Option<crate::scene_ir::PaperSpaceMeasureBreakdown>,
}

/// Decimal digit for dimension text: ASCII `0-9` and full-width `０-９`.
fn is_dim_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

/// End offset of the run of [`is_dim_digit`] characters starting at `i` (`i` when none).
fn dim_digits_end(s: &str, i: usize) -> usize {
    s.get(i..).map_or(i, |rest| {
        i + rest.chars().take_while(|&c| is_dim_digit(c)).map(char::len_utf8).sum::<usize>()
    })
}

/// Leftmost `[-+]?digits(.digits)?` token in `s` (zero-regex lexer, #279).
fn first_number_token(s: &str) -> Option<&str> {
    s.char_indices().find_map(|(i, c)| {
        let digits_at = if matches!(c, '-' | '+') { i + 1 } else { i };
        let int_end = dim_digits_end(s, digits_at);
        if int_end == digits_at {
            return None;
        }
        let frac_end = match s.get(int_end..).and_then(|r| r.strip_prefix('.')) {
            Some(_) if dim_digits_end(s, int_end + 1) > int_end + 1 => dim_digits_end(s, int_end + 1),
            _ => int_end,
        };
        s.get(i..frac_end)
    })
}

/// First signed decimal number in a dimension text (`"R12.5"` -> 12.5); `None` when the
/// first number token does not parse (full-width digits).
pub(crate) fn parse_first_number(s: &str) -> Option<f64> {
    first_number_token(s)?.parse::<f64>().ok()
}

/// `digits ~ digits` range such as `10～15` (zero-regex lexer, #279).
fn has_numeric_range(s: &str) -> bool {
    s.char_indices().any(|(i, c)| {
        matches!(c, '~' | '～')
            && s[..i].trim_end().chars().next_back().is_some_and(is_dim_digit)
            && s[i + c.len_utf8()..].trim_start().chars().next().is_some_and(is_dim_digit)
    })
}

fn parse_claimed_area_m2(s: &str) -> Option<f64> {
    crate::format_units::parse_claimed_area_m2(s)
}

/// Deterministic zero-regex lexer for parametric ratio/product dimension formulas
/// such as `DN/2`, `L/3`, `H/4`, `2*D`, or `D*2`. Intentionally excludes `-` and `+`
/// so ordinary axis/component codes (`A-1`, `M-20`, `P+1`, `B-12`) are never skipped.
fn is_symbolic_formula_dim(s: &str) -> bool {
    let is_var = |t: &str| {
        !t.is_empty() && t.len() <= 4 && t.bytes().all(|b| b.is_ascii_alphabetic())
    };
    let is_num = |t: &str| {
        !t.is_empty()
            && t.bytes().any(|b| b.is_ascii_digit())
            && t.parse::<f64>().is_ok_and(|v| v.is_finite() && v > 0.0)
    };
    let mut has_formula = false;
    for part in s.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';')) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let part_is_formula = ['/', '*'].into_iter().any(|op| {
            p.split_once(op).is_some_and(|(lhs, rhs)| {
                let (lhs, rhs) = (lhs.trim(), rhs.trim());
                (is_var(lhs) && is_num(rhs)) || (is_num(lhs) && is_var(rhs))
            })
        });
        if part_is_formula {
            has_formula = true;
        } else if is_num(p) {
            // Standalone numeric value alongside a parenthesized detail/grid callout such as
            // "3600 (B/2)" or "2400 (A/3)" is a real measurable dimension, not a formula.
            return false;
        }
    }
    has_formula
}

/// Whether an explicit override's raw `shown / measured` ratio agrees with a valid drawing scale
/// or with identity (`1:1`, i.e. the override restates the measurement). Uses the same inclusive
/// band as scale snapping, so a ratio that snaps to a valid scale is never a mismatch against it.
fn override_ratio_matches_valid_scale(ratio: f64, valid_scales: &[f64]) -> bool {
    use crate::scale_consensus::within_standard_snap_band;
    within_standard_snap_band(ratio, 1.0)
        || valid_scales.iter().any(|&s| within_standard_snap_band(ratio, s))
}

fn is_descriptive_or_range_dim(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    if has_numeric_range(trimmed) || is_symbolic_formula_dim(trimmed) {
        return true;
    }
    // Structural prose detector: remove digits, common engineering unit/symbol tokens and punctuation;
    // descriptive process labels like "支护滞后掌子面10～15m进行" retain >= 4 prose characters.
    let mut cleaned = trimmed
        .replace("mm", " ")
        .replace("cm", " ")
        .replace("dm", " ")
        .replace("km", " ")
        .replace("MM", " ")
        .replace("CM", " ")
        .replace("Mpa", " ")
        .replace("MPa", " ");
    for sym in [
        "Φ", "φ", "Ø", "∅", "±", "×", "°", "㎡", "m2", "m3", "m²", "m³", "DIA", "REF", "TYP",
        "MAX", "MIN",
    ] {
        cleaned = cleaned.replace(sym, " ");
    }
    let prose_chars = cleaned
        .chars()
        .filter(|c| {
            !c.is_ascii_digit()
                && !c.is_whitespace()
                && !matches!(
                    c,
                    '+' | '-' | '*' | '/' | '=' | '.' | ',' | ':' | ';' | '(' | ')' | '[' | ']'
                        | '{' | '}' | '<' | '>' | '%' | '~' | '～' | '—' | '－' | '"' | '\''
                        | 'R' | 'r' | 'D' | 'd' | 'L' | 'l' | 'H' | 'h' | 'B' | 'b' | 'M' | 'm'
                        | 'C' | 'c'
                )
        })
        .count();
    prose_chars >= 4
}

fn is_standard_dim_annotation(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return true;
    }
    let norm = trimmed
        .to_ascii_uppercase()
        .replace('(', " ")
        .replace(')', " ")
        .replace('/', " ")
        .replace(',', " ");
    let tokens: Vec<&str> = norm
        .split_whitespace()
        .map(|t| t.trim_matches('.'))
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    tokens
        .iter()
        .all(|&tok| crate::format_units::is_standard_dim_annotation_token(tok))
}

// Single-source-of-truth point-in-polygon lives in `crate::scene_ir::point_in_polygon`.
use crate::scene_ir::point_in_polygon;

fn point_to_bbox_dist(px: f64, py: f64, bb: [f64; 4]) -> f64 {
    let dx = if px < bb[0] {
        bb[0] - px
    } else if px > bb[2] {
        px - bb[2]
    } else {
        0.0
    };
    let dy = if py < bb[1] {
        bb[1] - py
    } else if py > bb[3] {
        py - bb[3]
    } else {
        0.0
    };
    dx.hypot(dy)
}

pub fn audit_impl(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<AuditOutcome, String> {
    audit_impl_opts(path_str, layout_arg, auto_rotate, None, &[])
}

pub fn audit_impl_opts(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<AuditOutcome, String> {
    audit_impl_opts_with_gap_tol(path_str, layout_arg, auto_rotate, bbox_filter, layers, None)
}

pub fn audit_impl_opts_with_gap_tol(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
    gap_tol: Option<f64>,
) -> Result<AuditOutcome, String> {
    let p = Path::new(path_str);
    let (doc, _, _) = load_cached_doc(p)?;
    let mut out = audit_doc_filtered_with_source(
        &doc,
        Some(p),
        layout_arg,
        auto_rotate,
        gap_tol,
        bbox_filter,
        layers,
    )?;
    if crate::has_doc_completeness_degradation(out.degradation.reasons()) {
        if let Some(g) = out.total_gross_area_cad.take() {
            out.total_gross_area_cad_lower_bound = Some(g);
        }
        out.total_net_area_cad = None;
        out.net_area_error = crate::scene_ir::NetAreaError::new(None, None, crate::scene_ir::AreaCertainty::Unavailable);
        out.total_net_area_cad_lower_bound = None;
        out.loops_incomplete = true;
        out.noding_skipped = true;
        let doc_cap = if out.closed_loops_count == 0 {
            crate::scene_ir::AreaCertainty::Unavailable
        } else {
            crate::scene_ir::AreaCertainty::Partial
        };
        out.area_certainty = out.area_certainty.combine(doc_cap);
    }
    Ok(out)
}

pub fn audit_impl_ex(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    gap_tol: f64,
) -> Result<AuditOutcome, String> {
    audit_impl_opts_with_gap_tol(path_str, layout_arg, auto_rotate, None, &[], Some(gap_tol))
}

pub(crate) fn audit_doc(
    doc: &CadDocument,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<AuditOutcome, String> {
    audit_doc_filtered(doc, layout_arg, auto_rotate, None, None, &[])
}

#[allow(dead_code)]
pub(crate) fn audit_doc_ex(
    doc: &CadDocument,
    layout_arg: &str,
    auto_rotate: bool,
    gap_tol: f64,
) -> Result<AuditOutcome, String> {
    audit_doc_filtered(doc, layout_arg, auto_rotate, Some(gap_tol), None, &[])
}

pub(crate) fn audit_doc_filtered(
    doc: &CadDocument,
    layout_arg: &str,
    auto_rotate: bool,
    gap_tol_opt: Option<f64>,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<AuditOutcome, String> {
    audit_doc_filtered_with_source(
        doc,
        None,
        layout_arg,
        auto_rotate,
        gap_tol_opt,
        bbox_filter,
        layers,
    )
}

pub(crate) fn audit_doc_filtered_with_source(
    doc: &CadDocument,
    source_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    gap_tol_opt: Option<f64>,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<AuditOutcome, String> {
    crate::ensure_domain_hooks_registered();
    let gap_tol_opt = crate::error_classify::validate_gap_tol(gap_tol_opt)?;
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, source_path);
    let layer_states = build_layer_states(doc);
    let (eff_layout, layout_selection_reason, active_layout_per_tilemode) =
        crate::resolve_measure_layout_with_reason(doc, layout_arg, &layer_states)?;
    let scene = if let Some(sp) = source_path.and_then(|p| p.to_str()) {
        crate::scene_ir::load_or_build_scene_with_rotate(sp, &eff_layout, auto_rotate)?
    } else {
        std::sync::Arc::new(crate::scene_ir::build_normalized_scene_with_opts(
            doc,
            None,
            &eff_layout,
            auto_rotate,
            &[],
        )?)
    };
    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(doc, &eff_layout, &layer_states)?;
    let scale_ctx = crate::DrawingScaleContext::from_doc_and_ents(doc, &ents, &layer_states, &blk_bboxes);
    let layer_set: std::collections::HashSet<String> = layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let ucs_deg = scene.ucs_deg;
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
    let insunits = scene.units.insunits_code;
    let insunits_name = scene.units.name.to_ascii_lowercase();
    let unit_to_m2 = scene.units.to_meters.map(|m| m * m);
    let norm_bbox = bbox_filter.map(|[x0, y0, x1, y1]| [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]);

    // Build spatial index, text labels, leader list, and dimension audit inputs directly from
    // shared NormalizedScene (single source of truth: preserves XCLIP, Annotative, XREF,
    // WIPEOUT occlusion, and full MINSERT conservation with `query --type DIMENSION`).
    struct EntMeta {
        handle: String,
        etype: String,
        layer: String,
    }
    struct PendingDim {
        handle: String,
        layer: String,
        x: f64,
        y: f64,
        shown: String,
        override_text: String,
        measured_cad: f64,
        parsed_shown: Option<f64>,
        ratio: Option<f64>,
        is_explicit_override: bool,
    }
    let mut geom_metas: Vec<EntMeta> = Vec::new();
    let mut rtree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::new();
    let mut text_items: Vec<(f64, f64, &str, bool)> = Vec::new();
    // The text of a multileader belongs to its own lines, so it is no label for another leader.
    let mut leader_texts: HashSet<usize> = HashSet::new();
    let mut raw_leaders: Vec<(&'static str, [f64; 2], [f64; 2], String)> = Vec::new();
    let mut total_dims = 0usize;
    let mut dim_ratios: Vec<f64> = Vec::new();
    let mut pending_dims: Vec<PendingDim> = Vec::new();
    let mut dim_geom_records: Vec<crate::dim_audit::DimGeomRecord> = Vec::new();

    for ent in &scene.entities {
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if let Some(nb) = norm_bbox {
            if ent.bbox[2] < nb[0] || ent.bbox[0] > nb[2] || ent.bbox[3] < nb[1] || ent.bbox[1] > nb[3] {
                continue;
            }
        }
        if !matches!(
            ent.etype.as_str(),
            "TEXT" | "MTEXT" | "LEADER" | "MULTILEADER" | "VIEWPORT"
        ) {
            let idx = geom_metas.len();
            geom_metas.push(EntMeta {
                handle: ent.handle_hex.clone(),
                etype: ent.etype.clone(),
                layer: ent.layer.clone(),
            });
            rtree_items.push(GeomWithData::new(
                Rectangle::from_corners([ent.bbox[0], ent.bbox[1]], [ent.bbox[2], ent.bbox[3]]),
                idx,
            ));
        }
        if let Some(txt) = ent.text.as_deref() {
            if !ent.occluded_by_wipeout && !txt.trim().is_empty() {
                let cx = 0.5 * (ent.bbox[0] + ent.bbox[2]);
                let cy = 0.5 * (ent.bbox[1] + ent.bbox[3]);
                if ent.multileader.is_some() {
                    leader_texts.insert(text_items.len());
                }
                text_items.push((cx, cy, txt.trim(), ent.space.eq_ignore_ascii_case(&raw_layout)));
            }
        }
        match ent.etype.as_str() {
            "DIMENSION" if !ent.occluded_by_wipeout => {
                total_dims += 1;
                if let Some(dim) = ent.dimension.as_deref() {
                    let [rx, ry] = dim.text_middle_point.unwrap_or([
                        0.5 * (ent.bbox[0] + ent.bbox[2]),
                        0.5 * (ent.bbox[1] + ent.bbox[3]),
                    ]);
                    let is_angular = dim.is_angular();
                    let ov = dim.override_text.clone().unwrap_or_default();
                    let ov_clean = if ov.is_empty() {
                        String::new()
                    } else {
                        decode_ctx.strip_mtext(&ov, "").trim().to_string()
                    };
                    let has_assoc = ov.contains("<>") || ov_clean.contains("<>");
                    let is_explicit = !ov_clean.is_empty() && !has_assoc;
                    let shown = ent.text.clone().unwrap_or_default();
                    if let Some(base_meas) = dim.measured_cad {
                        // Recover exact directional measurement span from projected scene defpoints
                        // when inside a block (handles non-uniform block scale e.g. sx=2, sy=1).
                        let geom_meas = if !is_angular && !ent.block_path.is_empty() {
                            match dim.dimension_type {
                                "linear" => dim
                                    .defpoint1
                                    .zip(dim.defpoint2)
                                    .zip(dim.direction)
                                    .map(|((p1, p2), u)| {
                                        ((p2[0] - p1[0]) * u[0] + (p2[1] - p1[1]) * u[1]).abs()
                                    })
                                    .filter(|&v| v.is_finite() && v > scale_ctx.geom_eps())
                                    .unwrap_or(base_meas),
                                "aligned" | "radius" | "diameter" => dim
                                    .defpoint1
                                    .zip(dim.defpoint2)
                                    .map(|(p1, p2)| (p2[0] - p1[0]).hypot(p2[1] - p1[1]))
                                    .filter(|&v| v.is_finite() && v > scale_ctx.geom_eps())
                                    .unwrap_or(base_meas),
                                _ => base_meas,
                            }
                        } else {
                            base_meas
                        };
                        let dimlfac_eff = if is_angular {
                            1.0
                        } else {
                            dim.dimlfac.unwrap_or(1.0)
                        };
                        let meas = geom_meas * dimlfac_eff;
                        if meas.is_finite() && meas.abs() > scale_ctx.geom_eps() && !shown.is_empty() {
                            let parsed = crate::cad_protocol::parse_dim_physical_value(&shown)
                                .or_else(|| parse_first_number(&shown));
                            let ratio = parsed.filter(|&v| v > 0.0).map(|v| v / meas.abs());
                            let is_dyn_constraint =
                                cad_kernel::is_dynamic_constraint_layer(&ent.layer);
                            if (!is_explicit || is_dyn_constraint) && !is_angular {
                                if let Some(r) = ratio {
                                    if r > 1e-4 && r < 1e5 {
                                        dim_ratios.push(r);
                                    }
                                }
                            }
                            if !is_dyn_constraint
                                && !is_angular
                                && !is_standard_dim_annotation(&shown)
                                && !is_descriptive_or_range_dim(&shown)
                                && matches!(dim.dimension_type, "linear" | "aligned")
                            {
                                if let (Some(p1), Some(p2), Some(lp), Some(axis_u)) = (
                                    dim.defpoint1,
                                    dim.defpoint2,
                                    dim.dim_line_point,
                                    dim.direction,
                                ) {
                                    dim_geom_records.push(crate::dim_audit::DimGeomRecord {
                                        handle: ent.handle_hex.clone(),
                                        layer: ent.layer.clone(),
                                        text_xy: [rx, ry],
                                        defpoint1: p1,
                                        defpoint2: p2,
                                        dim_line_point: lp,
                                        axis_u,
                                        shown: shown.clone(),
                                        measured_cad: meas.abs(),
                                        parsed_shown: parsed,
                                    });
                                }
                            }
                            pending_dims.push(PendingDim {
                                handle: ent.handle_hex.clone(),
                                layer: ent.layer.clone(),
                                x: r2(rx),
                                y: r2(ry),
                                shown,
                                override_text: ov,
                                measured_cad: r2(meas),
                                parsed_shown: parsed,
                                // Raw: the valid-scale match needs full precision (enlargements),
                                // and the emitted ratio keeps 12 significant digits, not 2 decimals.
                                ratio,
                                is_explicit_override: is_explicit,
                            });
                        }
                    }
                }
            }
            "LEADER" if ent.points.len() >= 2 => {
                let tip = ent.points[0];
                let tail = ent.points[ent.points.len() - 1];
                raw_leaders.push(("LEADER", tip, tail, String::new()));
            }
            "MULTILEADER" => {
                let txt = ent.text.clone().unwrap_or_default();
                if let Some(ml) = ent.multileader.as_deref() {
                    if !ml.leaders.is_empty() {
                        for leader in &ml.leaders {
                            if leader.len() >= 2 {
                                let tip = leader[0];
                                let tail = ml.content_at.unwrap_or(leader[leader.len() - 1]);
                                raw_leaders.push(("MULTILEADER", tip, tail, txt.clone()));
                            }
                        }
                    } else if ent.points.len() >= 2 {
                        let tip = ent.points[0];
                        let tail = ml.content_at.unwrap_or(ent.points[ent.points.len() - 1]);
                        raw_leaders.push(("MULTILEADER", tip, tail, txt));
                    }
                } else if ent.points.len() >= 2 {
                    let tip = ent.points[0];
                    let tail = ent.points[ent.points.len() - 1];
                    raw_leaders.push(("MULTILEADER", tip, tail, txt));
                }
            }
            _ => {}
        }
    }

    // Multi-scale dimension clustering (shared deterministic consensus, fixes #1626 & precision).
    let clusters = crate::scale_consensus::cluster_scale_ratios(&dim_ratios);
    let inferred_scale = clusters.first().map(|c| c.0);
    let inferred_scale_unavailable_reason = if inferred_scale.is_some() {
        None
    } else if total_dims == 0 {
        Some("no_dimensions_in_layout".to_string())
    } else {
        Some("no_clustered_dimension_ratios".to_string())
    };
    let scale_clusters: Vec<ScaleCluster> = clusters
        .iter()
        .take(5)
        .enumerate()
        .map(|(i, &(scale, count))| ScaleCluster {
            scale,
            count,
            is_primary: i == 0,
        })
        .collect();
    let valid_scales: Vec<f64> = scale_clusters
        .iter()
        .filter(|c| c.is_primary || c.count >= 2)
        .map(|c| c.scale)
        .collect();
    let matches_valid_scale = |ratio: Option<f64>| {
        ratio.is_some_and(|r| override_ratio_matches_valid_scale(r, &valid_scales))
    };

    let non_constraint_explicit: Vec<&PendingDim> = pending_dims
        .iter()
        .filter(|pd| {
            pd.is_explicit_override
                && !cad_kernel::is_dynamic_constraint_layer(&pd.layer)
                && !is_standard_dim_annotation(&pd.shown)
        })
        .collect();
    let descriptive_cnt = non_constraint_explicit
        .iter()
        .filter(|pd| !matches_valid_scale(pd.ratio) && is_descriptive_or_range_dim(&pd.shown))
        .count();
    let explicit_cnt = non_constraint_explicit.len();
    let dominant_cluster_cnt = scale_clusters.first().map(|c| c.count).unwrap_or(0);
    let all_explicit_descriptive = explicit_cnt >= 1 && descriptive_cnt == explicit_cnt;
    let unclustered_explicit = explicit_cnt >= 4
        && (descriptive_cnt * 2 >= explicit_cnt
            || (dominant_cluster_cnt <= 1 && dim_ratios.is_empty()));
    let is_schematic_regime = all_explicit_descriptive || unclustered_explicit;
    let drawing_regime: &'static str = if is_schematic_regime {
        "schematic_or_diagram"
    } else if scale_clusters.is_empty() {
        "unknown"
    } else if scale_clusters
        .iter()
        .filter(|c| !c.is_primary && c.count >= 2)
        .count()
        > 0
    {
        "multi_scale_detail"
    } else {
        "scaled_detail"
    };

    let mut dim_anomalies: Vec<DimAnomaly> = Vec::new();
    let mut schematic_dim_notes: Vec<DimAnomaly> = Vec::new();
    for pd in pending_dims {
        if !pd.is_explicit_override {
            continue;
        }
        if is_standard_dim_annotation(&pd.shown)
            || cad_kernel::is_dynamic_constraint_layer(&pd.layer)
        {
            continue;
        }
        let is_desc = is_descriptive_or_range_dim(&pd.shown);
        if is_desc {
            if !matches_valid_scale(pd.ratio) {
                schematic_dim_notes.push(DimAnomaly {
                    handle: pd.handle,
                    layer: pd.layer,
                    x: pd.x,
                    y: pd.y,
                    shown: pd.shown,
                    override_text: pd.override_text,
                    measured_cad: pd.measured_cad,
                    parsed_shown: pd.parsed_shown,
                    ratio: pd.ratio.map(crate::round_sig12),
                    kind: "descriptive_or_range_note".to_string(),
                    severity: "info",
                    anomaly_class: "schematic_or_range_note",
                });
            }
            continue;
        }
        let (kind, sev, aclass) = if pd.ratio.is_some() {
            if matches_valid_scale(pd.ratio) {
                ("manual_override_same".to_string(), "low", "numeric_scale_match")
            } else {
                ("manual_override_mismatch".to_string(), "high", "numeric_scale_mismatch")
            }
        } else {
            ("manual_text_override".to_string(), "medium", "manual_text_override")
        };
        if sev != "low" {
            dim_anomalies.push(DimAnomaly {
                handle: pd.handle,
                layer: pd.layer,
                x: pd.x,
                y: pd.y,
                shown: pd.shown,
                override_text: pd.override_text,
                measured_cad: pd.measured_cad,
                parsed_shown: pd.parsed_shown,
                ratio: pd.ratio.map(crate::round_sig12),
                kind,
                severity: sev,
                anomaly_class: aclass,
            });
        }
    }
    let schematic_dim_notes_count = schematic_dim_notes.len();
    let dim_geom_audit = if is_schematic_regime {
        crate::dim_audit::DimGeomAuditResult::default()
    } else {
        crate::dim_audit::run_dim_geom_audit(
            &dim_geom_records,
            &scene,
            &raw_layout,
            norm_bbox,
            &scale_ctx,
        )
    };

    // Build R*-tree and bind every leader to nearest geometry + text
    const MAX_LEADERS: usize = 1000;
    let leaders_total = raw_leaders.len();
    let leaders_truncated = leaders_total > MAX_LEADERS;
    let max_leader_text_d = scale_ctx.leader_text_max_dist();
    let max_leader_geom_d2 = scale_ctx.leader_geom_max_dist().powi(2);
    let max_leader_text_d2 = max_leader_text_d * max_leader_text_d;
    let leader_tie_tol_sq = scale_ctx.coincident_tol().powi(2);
    let text_rtree_items: Vec<GeomWithData<[f64; 2], usize>> = text_items
        .iter()
        .enumerate()
        .filter(|(idx, _)| !leader_texts.contains(idx))
        .map(|(idx, &(tx, ty, _, _))| GeomWithData::new([tx, ty], idx))
        .collect();
    let text_rtree = RTree::bulk_load(text_rtree_items);
    let rtree = RTree::bulk_load(rtree_items);
    let mut leader_bindings: Vec<LeaderBinding> = Vec::with_capacity(leaders_total.min(MAX_LEADERS));
    for (ltype, tip, tail, mut txt) in raw_leaders.into_iter().take(MAX_LEADERS) {
        if txt.is_empty() && !text_items.is_empty() {
            if let Some((item, d2)) = text_rtree.nearest_neighbor_with_distance_2(tail) {
                if d2 <= max_leader_text_d2 {
                    txt = text_items[item.data].2.to_owned();
                }
            }
        }
        // Use `nearest_neighbor_iter_with_distance_2` so enclosing outer borders (`d2 == 0`) do not
        // arbitrarily shadow smaller local geometry whose AABB also contains `tip`.
        let mut best_cand: Option<(usize, f64, f64)> = None; // (geom_idx, d2, aabb_area)
        for (item, d2) in rtree.nearest_neighbor_iter_with_distance_2(tip) {
            if d2 > max_leader_geom_d2 {
                break;
            }
            let env = item.envelope();
            let lo = env.lower();
            let hi = env.upper();
            let area = ((hi[0] - lo[0]).max(0.0)) * ((hi[1] - lo[1]).max(0.0));
            match best_cand {
                None => {
                    best_cand = Some((item.data, d2, area));
                    if d2 > 0.0 {
                        break;
                    }
                }
                Some((_, best_d2, best_area)) => {
                    if d2 > best_d2 + leader_tie_tol_sq {
                        break;
                    }
                    if area < best_area {
                        best_cand = Some((item.data, d2, area));
                    }
                }
            }
        }
        let (th, tt, tl, td) = if let Some((geom_idx, d2, _)) = best_cand {
            let meta = &geom_metas[geom_idx];
            (
                Some(meta.handle.clone()),
                Some(meta.etype.to_string()),
                Some(meta.layer.clone()),
                Some(r2(d2.sqrt())),
            )
        } else {
            (None, None, None, None)
        };
        leader_bindings.push(LeaderBinding {
            leader_type: ltype,
            tip: [r2(tip[0]), r2(tip[1])],
            text: txt,
            target_handle: th,
            target_type: tt,
            target_layer: tl,
            target_distance: td,
        });
    }

    // Reuse unified scene_ir loop + NonZero i_overlay engine (guarantees C: measure == loops == audit).
    // On explicit PaperSpace layouts, isolate native paper geometry from viewport model geometry via
    // `compute_paperspace_measure_breakdown` so paper units and model units are NEVER summed together.
    let is_paper_layout = !scene.is_model_space;
    let (paper_space_breakdown, loop_summary) = if is_paper_layout {
        let (bd, native) = crate::scene_ir::paperspace_measure_with_visibility(
            doc, &raw_layout, &scene, layers, bbox_filter, false, false, None, None, gap_tol_opt,
        )?;
        (Some(bd), std::borrow::Cow::Owned(native))
    } else {
        (None, crate::scene_ir::compute_closed_loops_with_gap_tol(
            &scene, layers, bbox_filter, gap_tol_opt,
        ))
    };
    let open_segments_processed = loop_summary.open_segments_processed;
    let stitched_open_cycles = loop_summary.stitched_open_cycles;
    let noding_skipped = if let Some(ref ps) = paper_space_breakdown {
        ps.paper_degraded
    } else {
        loop_summary.degraded
    };
    let loops_incomplete = if let Some(ref ps) = paper_space_breakdown {
        ps.paper_loops_incomplete
    } else {
        loop_summary.loops_incomplete
    };
    let mut degraded_reasons = if let Some(ref ps) = paper_space_breakdown {
        ps.paper_degraded_reasons.clone()
    } else {
        loop_summary.degraded_reasons.clone()
    };
    scene.append_doc_reasons(&mut degraded_reasons);
    let mut degradation = cad_kernel::DegradationMeta::from_reasons(degraded_reasons);
    if noding_skipped {
        degradation.mark_degraded();
    }
    let excluded_nonplot_layers = if let Some(ref ps) = paper_space_breakdown {
        ps.paper_excluded_nonplot_layers.clone()
    } else {
        loop_summary.excluded_nonplot_layers.clone()
    };
    let closed_rows = paper_space_breakdown.as_ref().map_or(&loop_summary.rows, |ps| &ps.paper_rows);
    let closed_loops_count = closed_rows.len();
    let (clustered_loop_count, touching_holes) = crate::scene_ir::loop_evidence_counts(closed_rows);
    let overlay_shapes_count = loop_summary.overlay_shapes_count;
    let (net_raw, net_certainty) = paper_space_breakdown.as_ref().map_or(
        (loop_summary.total_net_area, loop_summary.area_certainty),
        |ps| (ps.paper.net_before_rounding, ps.paper.area_certainty),
    );
    let total_net_area_cad = net_raw.map(crate::round_sig12);
    let total_gross_area_cad = if let Some(ref ps) = paper_space_breakdown {
        ps.paper.total_gross_area.map(crate::round_sig12)
    } else {
        loop_summary.total_gross_area.map(crate::round_sig12)
    };
    let total_net_area_cad_lower_bound = if paper_space_breakdown.is_some() {
        None
    } else {
        loop_summary.total_net_area_lower_bound.map(crate::round_sig12)
    };
    let total_gross_area_cad_lower_bound = if paper_space_breakdown.is_some() {
        None
    } else {
        loop_summary.total_gross_area_lower_bound.map(crate::round_sig12)
    };

    let raw_unit_mismatch = crate::detect_unit_mismatch_from_texts(
        doc.header.insertion_units,
        scene.unit_note_texts(false),
    );
    let declared_unit_vote = crate::detect_declared_unit_vote_from_texts(
        scene.unit_note_texts(false),
        bbox_filter.is_some(),
    );
    let header_to_m = unit_to_m2.map(|u| u.sqrt());
    let local_dim_samples = scene.dim_samples_view(bbox_filter);
    let scene_evidence = scene.host_scale_evidence(bbox_filter, false);
    let (resolved_to_m, _cal_scale, _scale_source, m2_reason, emit_unit_warn) =
        crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            insunits,
            header_to_m,
            raw_unit_mismatch.as_ref(),
            &declared_unit_vote,
            &local_dim_samples,
            scene.pdf_scale_provenance.as_ref(),
            &scene_evidence,
        );
    let effective_unit_to_m2 = resolved_to_m.map(|m| m * m);
    // A single explicit global declaration can check an annotation without
    // certifying the model scale. Never fall back on a conflicted vote.
    let check_unit_to_m2 = effective_unit_to_m2.or_else(|| {
        (m2_reason.as_deref() == Some("no_calibrating_dimensions"))
            .then(|| declared_unit_vote.verified_len_to_m().map(|m| m * m)).flatten()
    });
    let unit_mismatch_warning = if emit_unit_warn {
        raw_unit_mismatch
    } else {
        None
    };

    const MAX_TOP_LOOPS: usize = 500;
    let loops_total = closed_loops_count;
    let loops_truncated = loops_total > MAX_TOP_LOOPS;

    let mut top_loops: Vec<TopologyLoop> = Vec::with_capacity(loops_total.min(MAX_TOP_LOOPS));
    for (i, row) in closed_rows.iter().take(MAX_TOP_LOOPS).enumerate() {
        let lbl = row
            .contained_texts
            .first()
            .cloned()
            .or_else(|| {
                let env = AABB::from_corners([row.bbox[0], row.bbox[1]], [row.bbox[2], row.bbox[3]]);
                text_rtree
                    .locate_in_envelope_intersecting(env)
                    .map(|nb| nb.data)
                    .filter(|&ti| !is_paper_layout || text_items[ti].3)
                    .min()
                    .map(|ti| text_items[ti].2.to_owned())
            });
        let area_m2 = if is_paper_layout {
            None
        } else {
            effective_unit_to_m2.map(|f| r3(row.area * f))
        };
        let src: &'static str = match row.source.as_str() {
            "lwpolyline" => "lwpolyline",
            "polyline" | "polyline2d" => "polyline2d",
            "circle" => "circle",
            "ellipse" => "ellipse",
            "spline" => "spline",
            "region" => "region",
            _ => "stitched_segments",
        };
        top_loops.push(TopologyLoop {
            index: i + 1,
            source: src,
            layer: row.layer.clone(),
            area_cad: r2(row.area),
            area_m2_mm_unit: if is_paper_layout {
                None
            } else {
                resolved_to_m
                    .filter(|&m| (m - 1e-3).abs() < 1e-9)
                    .map(|_| (row.area * 1e-6 * 1000.0).round() / 1000.0)
            },
            area_m2,
            bbox: [
                r2(row.bbox[0]),
                r2(row.bbox[1]),
                r2(row.bbox[2]),
                r2(row.bbox[3]),
            ],
            label_source: lbl.as_ref().map(|_| if row.contained_texts.is_empty() {
                "bbox_candidate"
            } else {
                "contained_text"
            }),
            label: lbl,
        });
    }

    // Cross-check claimed m² areas in drawing texts using R*-Tree spatial lookup
    const MAX_AREA_CHECKS: usize = 100;
    // Sheet units cannot validate a real-world square-metre claim.
    let (check_rows, check_texts) = if is_paper_layout {
        (&[][..], &[][..])
    } else {
        (closed_rows.as_slice(), text_items.as_slice())
    };
    let loop_rtree = RTree::bulk_load(
        check_rows.iter()
            .enumerate()
            .map(|(ri, f)| {
                let tol = cad_kernel::ScaleContext::bbox_pad_rel(f.bbox, 0.25);
                GeomWithData::new(
                    Rectangle::from_corners(
                        [f.bbox[0] - tol, f.bbox[1] - tol],
                        [f.bbox[2] + tol, f.bbox[3] + tol],
                    ),
                    ri,
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut area_checks: Vec<AreaCheckItem> = Vec::new();
    let mut area_checks_truncated = false;
    let mut skipped_table_cells = 0usize;
    let table_bboxes: Vec<[f64; 4]> = if !check_texts.is_empty()
        && check_texts.iter().any(|(_, _, txt, _)| parse_claimed_area_m2(txt).is_some())
    {
        let t_items: Vec<crate::geometry_core::TextItem> = check_texts
            .iter()
            .map(|&(tx, ty, txt, _)| crate::geometry_core::TextItem {
                x: tx,
                y: ty,
                cx: tx,
                cy: ty,
                text: txt.to_owned(),
                height: scale_ctx.median_text_h,
                ..Default::default()
            })
            .collect();
        let (gt, _, _, _) = crate::titleblock_tables::extract_grid_tables_rs(
            doc, &ents, &layer_states, &t_items, &[], None, false, 1.0, 0.0,
        );
        gt.into_iter()
            .filter(|t| t.row_count >= 2 && t.col_count >= 2)
            .map(|t| t.bbox)
            .collect()
    } else {
        Vec::new()
    };
    for (tx, ty, txt, _) in check_texts {
        if let Some(claimed) = parse_claimed_area_m2(txt) {
            if claimed <= 0.0 {
                continue;
            }
            if area_checks.len() >= MAX_AREA_CHECKS {
                area_checks_truncated = true;
                break;
            }
            let pt_env = AABB::from_corners([*tx, *ty], [*tx, *ty]);
            let mut near_ids: Vec<usize> = loop_rtree
                .locate_in_envelope_intersecting(pt_env)
                .map(|nb| nb.data)
                .collect();
            near_ids.sort_unstable();
            let containing: Vec<&crate::scene_ir::ClosedLoopRow> = near_ids
                .iter()
                .map(|&ri| &check_rows[ri])
                .filter(|f| {
                    *tx >= f.bbox[0]
                        && *tx <= f.bbox[2]
                        && *ty >= f.bbox[1]
                        && *ty <= f.bbox[3]
                        && point_in_polygon(*tx, *ty, &f.vertices)
                })
                .collect();
            let candidate_faces: Vec<&crate::scene_ir::ClosedLoopRow> = if !containing.is_empty() {
                containing
            } else {
                near_ids
                    .iter()
                    .map(|&ri| &check_rows[ri])
                    .filter(|f| {
                        let tol = cad_kernel::ScaleContext::bbox_pad_rel(f.bbox, 0.25);
                        point_to_bbox_dist(*tx, *ty, f.bbox) <= tol
                    })
                    .collect()
            };

            let best_row = candidate_faces
                .into_iter()
                .min_by(|a, b| a.area.total_cmp(&b.area));
            if let Some(row) = best_row {
                let is_table_cell = table_bboxes.iter().any(|&tb| {
                    let pad = cad_kernel::ScaleContext::bbox_pad_rel(tb, 0.02);
                    let tb_area = (tb[2] - tb[0]).max(0.0) * (tb[3] - tb[1]).max(0.0);
                    let row_area = (row.bbox[2] - row.bbox[0]).max(0.0) * (row.bbox[3] - row.bbox[1]).max(0.0);
                    row.bbox[0] >= tb[0] - pad
                        && row.bbox[1] >= tb[1] - pad
                        && row.bbox[2] <= tb[2] + pad
                        && row.bbox[3] <= tb[3] + pad
                        && row_area < tb_area * 0.9
                });
                if is_table_cell {
                    skipped_table_cells += 1;
                    continue;
                }
            }
            let best = best_row
                .and_then(|f| check_unit_to_m2.map(|factor| f.area * factor));

            let (matched, diff_pct, status) = if check_unit_to_m2.is_none() {
                (None, None, "unit_unknown")
            } else if let Some(m) = best {
                let pct = ((m - claimed).abs() / claimed) * 100.0;
                let st = if pct <= 5.0 {
                    "match"
                } else if pct <= 20.0 {
                    "close"
                } else {
                    "mismatch"
                };
                (Some(r2(m)), Some(r2(pct)), st)
            } else {
                (None, None, "no_loop")
            };
            area_checks.push(AreaCheckItem {
                text: (*txt).to_owned(),
                claimed_m2: claimed,
                matched_loop_area_m2: matched,
                rel_diff_pct: diff_pct,
                status,
            });
        }
    }

    Ok(AuditOutcome {
        ok: true,
        active_layout: decode_ctx.decode_text(&raw_layout, ""),
        layout_selection_reason,
        active_layout_per_tilemode,
        units_source: scene.units.units_source.clone(),
        ucs_deg,
        total_dims,
        inferred_scale,
        inferred_scale_unavailable_reason,
        scale_clusters,
        dim_anomalies,
        dim_anchor_anomalies: dim_geom_audit.anchor_anomalies,
        dim_anchor_anomalies_total: dim_geom_audit.anchor_total,
        dim_anchor_anomalies_truncated: dim_geom_audit.anchor_truncated,
        dim_chain_anomalies: dim_geom_audit.chain_anomalies,
        dim_chain_anomalies_total: dim_geom_audit.chain_total,
        dim_chain_anomalies_truncated: dim_geom_audit.chain_truncated,
        schematic_dim_notes,
        schematic_dim_notes_count,
        drawing_regime,
        leader_bindings,
        open_segments_processed,
        stitched_open_cycles,
        closed_loops_count,
        clustered_loop_count,
        touching_hole_candidate_count: std::num::NonZeroUsize::new(touching_holes),
        overlay_shapes_count,
        total_net_area_cad,
        net_area_error: crate::scene_ir::NetAreaError::new(net_raw, total_net_area_cad, net_certainty)
            .with_union(loop_summary.overlay_error, 1.),
        total_gross_area_cad,
        total_net_area_cad_lower_bound,
        total_gross_area_cad_lower_bound,
        loops_incomplete,
        unresolved_block_names: scene.unresolved_blocks.names.clone(),
        degradation,
        partial_reasons: loop_summary.partial_reasons.clone(),
        loop_work_used: loop_summary.loop_work_used,
        loop_work_limit: loop_summary.loop_work_limit,
        loop_elapsed_ms: loop_summary.loop_elapsed_ms,
        area_certainty: if let Some(ref ps) = paper_space_breakdown {
            ps.combined_area_certainty
        } else {
            loop_summary.area_certainty
        },
        excluded_nonplot_layers,
        top_loops,
        area_checks_unavailable_reason: if is_paper_layout {
            Some("paperspace_sheet_units_not_building_m2")
        } else if area_checks.is_empty() && skipped_table_cells > 0 {
            Some("claimed_areas_inside_table_use_measure_rooms")
        } else {
            None
        },
        area_checks,
        area_m2_unavailable_reason: if is_paper_layout {
            Some("paperspace_sheet_units_not_building_m2".into())
        } else if net_raw.is_none() {
            Some(crate::scene_ir::loop_area_unavailable_reason(
                &loop_summary.degraded_reasons, m2_reason,
            ))
        } else { m2_reason },
        leaders_total,
        leaders_truncated,
        loops_total,
        loops_truncated,
        area_checks_truncated,
        noding_skipped,
        insunits,
        insunits_name,
        unit_mismatch_warning,
        paper_space_breakdown,
    })
}

mod alignment;
mod hidden_frame;
use hidden_frame::{note_frame_change, HiddenFrame};
mod outline;
mod space_polyline;
use space_polyline::{diff_space_polyline, space_digest, space_points, space_within_tol};

// ===========================================================================
// 3. PURE-RUST 3-TIER REVISION DIFF (`diff` + Redline PDF/JPG)
// ===========================================================================
/// Maximum items listed in DiffOutcome::changes and representation_only_changes; counts stay exact.
pub const DIFF_CHANGES_LIMIT: usize = 500;

/// Tier 3 pairs straight segments per layer. A skipped layer falls back to
/// added/removed entities, so distinguish it from a capped list of proven matches.
#[derive(Default)]
struct DiffSegmentBudget {
    skipped_layers: usize,
    max_segments: usize,
}

impl DiffSegmentBudget {
    const LIMIT: usize = 20_000;

    fn allows_layer(&mut self, a: usize, b: usize) -> bool {
        let segments = a.max(b);
        if segments <= Self::LIMIT {
            return true;
        }
        self.skipped_layers += 1;
        self.max_segments = self.max_segments.max(segments);
        false
    }

    fn report(&self, degradation: &mut cad_kernel::DegradationMeta) {
        if self.skipped_layers > 0 {
            degradation.push(format!(
                "resource_limit_exceeded(diff_representation_segment_limit={},layers={},max_segments={})",
                Self::LIMIT, self.skipped_layers, self.max_segments
            ));
        }
    }
}

#[derive(Serialize, Clone)]
pub struct DiffItem {
    pub status: &'static str, // "added" | "removed" | "modified"
    pub entity_type: String,
    pub layer: String,
    pub handle: String,
    pub bbox: [f64; 4],
    pub detail: String,
    /// file_a handle of a matched or removed entity; in-memory only, never serialized.
    #[serde(skip)]
    pub source_handle: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct DiffAlignmentInfo {
    pub requested: bool,
    pub applied: bool,
    pub method: String,
    pub scale: f64,
    pub rotation_deg: f64,
    pub translation: [f64; 2],
    pub inliers: usize,
    pub total_landmarks: usize,
    pub rms_error: f64,
}

#[derive(Serialize, Clone)]
pub struct UnitChange {
    pub from: i16,
    pub to: i16,
}

#[derive(Serialize, Clone)]
pub struct DocumentChanges {
    pub insunits: UnitChange,
}

#[derive(Serialize, Clone)]
pub struct DiffOutcome {
    pub ok: bool,
    pub file_a: String,
    pub file_b: String,
    pub layout: String,
    /// How `layout` was chosen, in the vocabulary of `measure` / `audit` (Scheme A, #1351).
    pub layout_selection_reason: String,
    /// Drawing B's layout under its `$TILEMODE`, reported beside the Scheme A choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_layout_per_tilemode: Option<String>,
    /// Drawing B's compared layout. The redline and `--with-axes` are drawn on B.
    #[serde(skip)]
    pub target_layout: String,
    pub total_a: usize,
    pub total_b: usize,
    pub unresolved_a: usize,
    pub unresolved_b: usize,
    pub unchanged: usize,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub changes: Vec<DiffItem>,
    pub redline_pdf: Option<String>,
    pub redline_jpg: Option<String>,
    #[serde(default)]
    pub changes_truncated: bool,
    #[serde(default)]
    pub revclouds_truncated: bool,
    #[serde(default)]
    pub total_changes: usize,
    /// Header changes do not count as entity edits or create redline boxes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_changes: Option<DocumentChanges>,
    /// Entities whose geometric segment multiset is identical across revisions despite
    /// representation differences (e.g. exploded LINEs vs closed LWPOLYLINE, or a hidden
    /// spline control frame).
    #[serde(default)]
    pub representation_only_changes: Vec<DiffItem>,
    /// Distinct B-side entities proved equivalent before applying the listing cap.
    pub representation_only_total: usize,
    /// Some proven matches are omitted from the list. Independent of changes_truncated.
    pub representation_only_truncated: bool,
    /// Document-wide derivations, independent of layout and geometric tolerance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineage: Option<crate::drawing::lineage::LineageDiff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alignment: Option<DiffAlignmentInfo>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
}

/// Continuous unquantized geometry summary for translation-invariant R*-tree tolerance
/// matching in `diff` (`V6-13`), eliminating grid-quantization rounding cliffs across `0.005`.
#[derive(Clone, Debug)]
enum DiffGeom {
    Line([f64; 2], [f64; 2]),
    Conic(crate::transform::ProjectedArc),
    Polyline {
        pts: Vec<[f64; 2]>,
        bulges: Vec<f64>,
        widths: Vec<[f64; 2]>,
        closed: bool,
    },
    Polygon(Vec<[f64; 2]>),
    /// The visible points of a 3D polyline.
    SpacePolyline {
        pts: Vec<[f64; 3]>,
        closed: bool,
    },
    MultiLeader {
        content_type: &'static str,
        content_at: Option<[f64; 2]>,
        leaders: Vec<Vec<[f64; 2]>>,
    },
    Spline {
        controls: crate::curves::SplineControls,
        closed: bool,
        degree: i32,
    },
    Text {
        height: f64,
        rotation: f64,
        aligned_rotation: f64,
    },
    TableOrOle(u64),
    Block {
        eff_name: String,
        rows: u16,
        cols: u16,
        row_sp: f64,
        col_sp: f64,
        sx: f64,
        sy: f64,
        rot_deg: f64,
        blk_hash: u64,
        att_hash: u64,
    },
    Other,
}

fn conic_within_tol(a: &crate::transform::ProjectedArc, b: &crate::transform::ProjectedArc, tol: f64) -> bool {
    let distance = |p: (f64, f64), q: (f64, f64)| (p.0-q.0).hypot(p.1-q.1);
    if a.full() != b.full() || distance(a.center, b.center) > tol {
        return false;
    }
    // The support radii in X, Y and a diagonal determine the symmetric
    // shape matrix, including shear, independent of the chosen start axis.
    let radius = |arc: &crate::transform::ProjectedArc, x: f64, y: f64| {
        (x * arc.u.0 + y * arc.u.1).hypot(x * arc.v.0 + y * arc.v.1)
    };
    let diagonal = std::f64::consts::FRAC_1_SQRT_2;
    for (x, y) in [(1., 0.), (0., 1.), (diagonal, diagonal), (diagonal, -diagonal)] {
        if (radius(a, x, y) - radius(b, x, y)).abs() > tol {
            return false;
        }
    }
    if a.full() {
        return true;
    }
    let max_r = a.u.0.hypot(a.u.1).max(a.v.0.hypot(a.v.1));
    if (a.sweep.abs() - b.sweep.abs()).abs() * max_r > tol {
        return false;
    }
    [false, true].into_iter().any(|rev| {
        [0., 0.5, 1.].into_iter().all(|t| {
            let s = if rev { 1.0 - t } else { t };
            distance(a.point(a.start + t * a.sweep), b.point(b.start + s * b.sweep)) <= tol
        })
    })
}

fn spline_within_tol(a: &crate::curves::SplineControls, b: &crate::curves::SplineControls, tol: f64) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    [false, true].into_iter().any(|rev| {
        a.iter().enumerate().all(|(i, p)| {
            let q = &b[if rev { b.len() - i - 1 } else { i }];
            p.len() == q.len() && p.iter().enumerate().all(|(j, u)| {
                let v = &q[if rev { q.len() - j - 1 } else { j }];
                (u[0] - v[0]).hypot(u[1] - v[1]).hypot(u[2] - v[2]) <= tol
                    && (u[3] - v[3]).abs() <= 16.0 * f64::EPSILON * u[3].max(v[3])
            })
        })
    })
}

/// Whether a turn and a change of scale move no point of a block reference by more than `tol`.
/// The angle or the ratio alone cannot tell: 0.2° move the far end of a 50 m block by 175 mm.
fn block_turn_and_scale_within_tol(
    ea: &DiffEnt, eb: &DiffEnt, turn_deg: f64, scales: [(f64, f64); 2], tol: f64,
) -> bool {
    let reach = [ea, eb].into_iter().fold(0.0_f64, |reach, e| {
        let ((x, y), (x0, y0, x1, y1)) = (e.anchor_xy, e.bbox);
        reach.max((x0 - x).abs().max((x1 - x).abs()).hypot((y0 - y).abs().max((y1 - y).abs())))
    });
    let moved = |(a, b): (f64, f64)| {
        let largest = a.abs().max(b.abs());
        if largest > 0.0 { (a - b).abs() / largest * reach } else { 0.0 }
    };
    turn_deg.to_radians() * reach <= tol && scales.into_iter().all(|s| moved(s) <= tol)
}

/// Scale-adaptive straightness / bulge-equivalence test for one polyline edge `p0 -> p1`.
///
/// Bulge is dimensionless (`tan(theta / 4)`); the arc's sagitta is exactly
/// `0.5 * chord * |bulge|`, so a bulge (or bulge delta) is negligible only when that sagitta is
/// within `tol` (floored by the edge's own float-noise `segment_zero_eps`). A fixed absolute
/// bulge cutoff instead hides 5 mm arcs on 100 m chords (#1143). Non-finite input is never within
/// tolerance (NaN comparisons are `false`).
fn bulge_sagitta_within_tol(p0: [f64; 2], p1: [f64; 2], bulge_delta: f64, tol: f64) -> bool {
    let chord = (p0[0] - p1[0]).hypot(p0[1] - p1[1]);
    0.5 * chord * bulge_delta.abs() <= tol.max(cad_kernel::ScaleContext::segment_zero_eps(p0, p1))
}

/// Continuous geometric equivalence within tolerance `tol`.
fn diff_geom_within_tol(ea: &DiffEnt, eb: &DiffEnt, tol: f64, check_attributes: bool) -> bool {
    if ea.etype != eb.etype || ea.layer != eb.layer || ea.text_val != eb.text_val
        || (check_attributes && ea.attribute_change(eb, tol).is_some())
    {
        return false;
    }
    let pt_d = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    match (&ea.geom, &eb.geom) {
        (DiffGeom::Line(a0, a1), DiffGeom::Line(b0, b1)) => same_segment(*a0, *a1, *b0, *b1, tol),
        (DiffGeom::Conic(a), DiffGeom::Conic(b)) => conic_within_tol(a, b, tol),
        (
            DiffGeom::Polyline {
                pts: pa,
                bulges: ba,
                widths: wa,
                closed: ca,
            },
            DiffGeom::Polyline {
                pts: pb,
                bulges: bb,
                widths: wb,
                closed: cb,
            },
        ) => {
            if ca != cb || pa.len() != pb.len() || pa.is_empty() {
                return false;
            }
            let n = pa.len();
            // Scale-adaptive sagitta tolerance: `delta_sagitta = 0.5 * chord_len * |b1 - b2| <= tol`
            // (replaces hardcoded `1e-2` which ignored 500 mm arc bulge errors on 100 m chords).
            let bulge_within_tol = |p0: [f64; 2], p1: [f64; 2], b1: f64, b2: f64| -> bool {
                bulge_sagitta_within_tol(p0, p1, b1 - b2, tol)
            };
            let widths_match = |i: usize, j: usize, rev: bool| {
                let [a, b] = wa[i];
                let [c, d] = wb[j];
                let (c, d) = if rev { (d, c) } else { (c, d) };
                (a - c).abs() <= tol && (b - d).abs() <= tol
            };
            let check_open = |rev: bool| -> bool {
                for i in 0..n {
                    let j = if rev { n - 1 - i } else { i };
                    if pt_d(pa[i], pb[j]) > tol {
                        return false;
                    }
                    if i + 1 < n {
                        let bi_val = ba[i];
                        let bj_val = if rev { -bb[n - 2 - i] } else { bb[i] };
                        if !bulge_within_tol(pa[i], pa[i + 1], bi_val, bj_val)
                            || !widths_match(i, if rev { n - 2 - i } else { i }, rev)
                        {
                            return false;
                        }
                    }
                }
                true
            };
            if !*ca {
                return check_open(false) || check_open(true);
            }
            // Closed polyline: exact dihedral D_n match (cyclic shift + optional reversal).
            // Only test shifts where pb[shift] is within `tol` of pa[0] -> O(n) average!
            for shift in 0..n {
                if pt_d(pa[0], pb[shift]) > tol {
                    continue;
                }
                let mut ok_fwd = true;
                for i in 0..n {
                    let j = (shift + i) % n;
                    let next_i = (i + 1) % n;
                    if pt_d(pa[i], pb[j]) > tol || !bulge_within_tol(pa[i], pa[next_i], ba[i], bb[j])
                        || !widths_match(i, j, false)
                    {
                        ok_fwd = false;
                        break;
                    }
                }
                if ok_fwd {
                    return true;
                }
                let mut ok_rev = true;
                for i in 0..n {
                    let j = (shift + n - i) % n;
                    let j_prev = (j + n - 1) % n;
                    let next_i = (i + 1) % n;
                    if pt_d(pa[i], pb[j]) > tol
                        || !bulge_within_tol(pa[i], pa[next_i], ba[i], -bb[j_prev])
                        || !widths_match(i, j_prev, true)
                    {
                        ok_rev = false;
                        break;
                    }
                }
                if ok_rev {
                    return true;
                }
            }
            false
        }
        (DiffGeom::SpacePolyline { pts: a, closed: ca }, DiffGeom::SpacePolyline { pts: b, closed: cb }) => {
            ca == cb && space_within_tol(a, b, *ca, tol)
        }
        (DiffGeom::Polygon(pa), DiffGeom::Polygon(pb)) => {
            if pa.len() != pb.len() || pa.is_empty() {
                return false;
            }
            let n = pa.len();
            for shift in 0..n {
                if pt_d(pa[0], pb[shift]) > tol {
                    continue;
                }
                if (0..n).all(|i| pt_d(pa[i], pb[(shift + i) % n]) <= tol)
                    || (0..n).all(|i| pt_d(pa[i], pb[(shift + n - i) % n]) <= tol)
                {
                    return true;
                }
            }
            false
        }
        (
            DiffGeom::MultiLeader {
                content_type: cta,
                content_at: ca,
                leaders: la,
            },
            DiffGeom::MultiLeader {
                content_type: ctb,
                content_at: cb,
                leaders: lb,
            },
        ) => {
            if cta != ctb || la.len() != lb.len() {
                return false;
            }
            let content_ok = match (ca, cb) {
                (None, None) => true,
                (Some(a), Some(b)) => pt_d(*a, *b) <= tol,
                _ => false,
            };
            content_ok
                && la.iter().zip(lb.iter()).all(|(pa, pb)| {
                    pa.len() == pb.len()
                        && pa.iter().zip(pb.iter()).all(|(&a, &b)| pt_d(a, b) <= tol)
                })
        }
        (
            DiffGeom::Spline { controls: a, closed: ca, degree: da },
            DiffGeom::Spline { controls: b, closed: cb, degree: db },
        ) => ca == cb && da == db && spline_within_tol(a, b, tol),
        (DiffGeom::Text { .. }, DiffGeom::Text { .. }) => {
            pt_d(ea.anchor_xy.into(), eb.anchor_xy.into()) <= tol
        }
        (DiffGeom::TableOrOle(ha), DiffGeom::TableOrOle(hb)) => {
            ha == hb
                && (ea.bbox.0 - eb.bbox.0)
                    .abs()
                    .max((ea.bbox.1 - eb.bbox.1).abs())
                    .max((ea.bbox.2 - eb.bbox.2).abs())
                    .max((ea.bbox.3 - eb.bbox.3).abs())
                    <= tol
        }
        (
            DiffGeom::Block {
                eff_name: na,
                rows: ra,
                cols: ca,
                row_sp: rsa,
                col_sp: csa,
                sx: sxa,
                sy: sya,
                rot_deg: rota,
                blk_hash: bha,
                att_hash: aha,
            },
            DiffGeom::Block {
                eff_name: nb,
                rows: rb,
                cols: cb,
                row_sp: rsb,
                col_sp: csb,
                sx: sxb,
                sy: syb,
                rot_deg: rotb,
                blk_hash: bhb,
                att_hash: ahb,
            },
        ) => {
            let mut rd = (rota - rotb).rem_euclid(360.0);
            if rd > 180.0 {
                rd = 360.0 - rd;
            }
            na == nb
                && ra == rb
                && ca == cb
                && bha == bhb
                && aha == ahb
                && (rsa - rsb).abs() <= tol
                && (csa - csb).abs() <= tol
                && (sxa - sxb).abs() <= 1e-3 * sxa.abs().max(1.0)
                && (sya - syb).abs() <= 1e-3 * sya.abs().max(1.0)
                && rd <= 0.25
                && block_turn_and_scale_within_tol(ea, eb, rd, [(*sxa, *sxb), (*sya, *syb)], tol)
                && (ea.anchor_xy.0 - eb.anchor_xy.0).hypot(ea.anchor_xy.1 - eb.anchor_xy.1) <= tol
        }
        (DiffGeom::Other, DiffGeom::Other) => {
            // Only match generic entities when bboxes are within tol AND exact hashes agree (e.g. non-hatch).
            // Hatch/Dimension use exact_sig unless auto_align_eps allows small corner shift.
            ea.etype != "HATCH"
                && (ea.bbox.0 - eb.bbox.0)
                    .abs()
                    .max((ea.bbox.1 - eb.bbox.1).abs())
                    .max((ea.bbox.2 - eb.bbox.2).abs())
                    .max((ea.bbox.3 - eb.bbox.3).abs())
                    <= tol
        }
        _ => false,
    }
}

struct DiffEnt {
    presentation: Option<u64>,
    handle: String,
    etype: &'static str,
    layer: String,
    bbox: (f64, f64, f64, f64),
    anchor_xy: (f64, f64),
    exact_sig: String,
    text_val: String,
    color: acadrust::Color,
    /// In lower case, because two drawings can spell the same name differently.
    linetype: String,
    lineweight: OwnLineweight,
    thickness: f64,
    elevation: f64,
    geom: DiffGeom,
    hidden_frame: HiddenFrame,
}

impl DiffEnt {
    fn attribute_change(&self, other: &Self, tol: f64) -> Option<&'static str> {
        if self.color != other.color {
            return Some("color");
        }
        if self.linetype != other.linetype {
            return Some("linetype");
        }
        if self.lineweight != other.lineweight {
            return Some("lineweight");
        }
        if self.presentation != other.presentation {
            return Some("presentation");
        }
        if (self.thickness - other.thickness).abs() > tol {
            return Some("thickness");
        }
        if (self.elevation - other.elevation).abs() > tol {
            return Some("elevation");
        }
        if let (
            DiffGeom::Text { height: ha, rotation: a, aligned_rotation: aligned },
            DiffGeom::Text { height: hb, rotation: b, .. },
        ) = (&self.geom, &other.geom) {
            if (ha - hb).abs() > tol {
                return Some("text height");
            }
            // A registered drawing may rotate labels with the sheet or keep
            // them upright. Compare angles modulo a turn, not in drawing units.
            let differs = |delta: f64| ((delta + PI).rem_euclid(TAU) - PI).abs() > 1e-9;
            if differs(a - b) && differs(aligned - b) {
                return Some("text rotation");
            }
        }
        None
    }
}

/// Reserve coincident pairs before admitting neighbors. Distance within a
/// tolerance is not transitive: even a self-diff can otherwise consume the
/// middle member of a chain and leave its two extremes as a false edit.
/// An unrounded box only narrows the search. Verify geometry and attributes
/// inside each bucket, consuming one occurrence at a time. Of several that look alike, the one
/// that also hides the same spline frame goes first. Returns the `(a, b)` pairs.
fn match_diff_signatures(
    a: &[DiffEnt],
    b: &[DiffEnt],
    [matched_a, matched_b]: [&mut [bool]; 2],
    tolerance: Option<f64>,
    frame_tol: f64,
) -> Vec<(usize, usize)> {
    let key = |e: &DiffEnt| {
        tolerance.is_none().then(|| {
            let (x0, y0, x1, y1) = e.bbox;
            [x0, y0, x1, y1].map(|v| if v == 0.0 { 0 } else { v.to_bits() })
        })
    };
    let tol = tolerance.unwrap_or_default();
    let mut buckets = HashMap::new();
    for (i, e) in a.iter().enumerate() {
        if !matched_a[i] {
            buckets.entry((e.exact_sig.as_str(), key(e))).or_insert_with(Vec::new).push(i);
        }
    }
    let mut pairs = Vec::new();
    // Every pair with the same frame first, so that the order of the objects decides nothing.
    for same_frame_only in [true, false] {
        for (bi, eb) in b.iter().enumerate() {
            if matched_b[bi] {
                continue;
            }
            let Some(list) = buckets.get_mut(&(eb.exact_sig.as_str(), key(eb))) else {
                continue;
            };
            // The frame goes first: it is the cheaper test to fail.
            let Some(pos) = list.iter().rposition(|&ai| {
                (!same_frame_only || a[ai].hidden_frame.same(&eb.hidden_frame, frame_tol))
                    && ((matches!(eb.geom, DiffGeom::Other) && a[ai].attribute_change(eb, tol).is_none())
                        || diff_geom_within_tol(&a[ai], eb, tol, true))
            }) else {
                continue;
            };
            let ai = list.swap_remove(pos);
            matched_a[ai] = true;
            matched_b[bi] = true;
            pairs.push((ai, bi));
        }
    }
    pairs
}

/// 2D orientation-preserving similarity transform:
/// `x' = a * x - b * y + tx`, `y' = b * x + a * y + ty`
/// where `scale = hypot(a, b)` and `rot_rad = atan2(b, a)`.
#[derive(Clone, Copy, Debug)]
struct Similarity2D {
    a: f64,
    b: f64,
    tx: f64,
    ty: f64,
    scale: f64,
    rot_rad: f64,
}

impl Similarity2D {
    fn from_ab_t(a: f64, b: f64, tx: f64, ty: f64) -> Option<Self> {
        let scale = a.hypot(b);
        if !scale.is_finite()
            || !(1e-4..=1e4).contains(&scale)
            || !tx.is_finite()
            || !ty.is_finite()
        {
            return None;
        }
        Some(Self {
            a,
            b,
            tx,
            ty,
            scale,
            rot_rad: b.atan2(a),
        })
    }

    #[inline]
    fn apply_pt(&self, x: f64, y: f64) -> (f64, f64) {
        let (vx, vy) = self.apply_vec(x, y);
        (vx + self.tx, vy + self.ty)
    }

    /// Linear part only: maps a displacement, so offsets stay free of the translation.
    #[inline]
    fn apply_vec(&self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x - self.b * y, self.b * x + self.a * y)
    }

    fn is_near_identity(&self, span_ref: f64, unchanged_tol: f64) -> bool {
        let scale = cad_kernel::ScaleContext::new(span_ref, span_ref, &[], 0, None);
        let trans_tol = scale.near_identity_trans_tol(unchanged_tol).value();
        (self.scale - 1.0).abs() < 1e-4
            && self.rot_rad.to_degrees().abs() < 0.01
            && self.tx.hypot(self.ty) < trans_tol
    }

    fn fit_two_pairs(
        p1: (f64, f64),
        q1: (f64, f64),
        p2: (f64, f64),
        q2: (f64, f64),
    ) -> Option<Self> {
        let dpx = p2.0 - p1.0;
        let dpy = p2.1 - p1.1;
        let den = dpx * dpx + dpy * dpy;
        let p_eps = cad_kernel::ScaleContext::segment_zero_eps([p1.0, p1.1], [p2.0, p2.1]);
        if den <= p_eps * p_eps {
            return None;
        }
        let dqx = q2.0 - q1.0;
        let dqy = q2.1 - q1.1;
        let q_eps = cad_kernel::ScaleContext::segment_zero_eps([q1.0, q1.1], [q2.0, q2.1]);
        if dqx * dqx + dqy * dqy <= q_eps * q_eps {
            return None;
        }
        let a = (dpx * dqx + dpy * dqy) / den;
        let b = (dpx * dqy - dpy * dqx) / den;
        let tx = q1.0 - (a * p1.0 - b * p1.1);
        let ty = q1.1 - (b * p1.0 + a * p1.1);
        Self::from_ab_t(a, b, tx, ty)
    }

    /// Closed-form 4-parameter linear least squares (exact Umeyama/Helmert 2D similarity).
    fn fit_least_squares(pairs: &[((f64, f64), (f64, f64))]) -> Option<(Self, f64)> {
        if pairs.len() < 2 {
            return None;
        }
        let n = pairs.len() as f64;
        let (mut pmx, mut pmy, mut qmx, mut qmy) = (0.0, 0.0, 0.0, 0.0);
        let mut max_p_mag = 0.0_f64;
        for &(p, q) in pairs {
            pmx += p.0;
            pmy += p.1;
            qmx += q.0;
            qmy += q.1;
            max_p_mag = max_p_mag.max(p.0.abs()).max(p.1.abs());
        }
        pmx /= n;
        pmy /= n;
        qmx /= n;
        qmy /= n;

        let mut den = 0.0;
        let mut num_a = 0.0;
        let mut num_b = 0.0;
        for &(p, q) in pairs {
            let dpx = p.0 - pmx;
            let dpy = p.1 - pmy;
            let dqx = q.0 - qmx;
            let dqy = q.1 - qmy;
            den += dpx * dpx + dpy * dpy;
            num_a += dpx * dqx + dpy * dqy;
            num_b += dpx * dqy - dpy * dqx;
        }
        let den_eps = (max_p_mag * 1e-12).powi(2).max(f64::MIN_POSITIVE);
        if den <= den_eps {
            return None;
        }
        let a = num_a / den;
        let b = num_b / den;
        let tx = qmx - (a * pmx - b * pmy);
        let ty = qmy - (b * pmx + a * pmy);
        let sim = Self::from_ab_t(a, b, tx, ty)?;
        let mut sq_err = 0.0;
        for &(p, q) in pairs {
            let tp = sim.apply_pt(p.0, p.1);
            let dx = tp.0 - q.0;
            let dy = tp.1 - q.1;
            sq_err += dx * dx + dy * dy;
        }
        let rms = (sq_err / n).sqrt();
        Some((sim, rms))
    }
}

fn collect_unique_landmarks(ents: &[DiffEnt]) -> HashMap<String, (f64, f64)> {
    // Primary: unique text strings (len >= 2) and unique block names
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut coords: HashMap<String, (f64, f64)> = HashMap::new();
    for e in ents {
        let key_opt = if !e.text_val.is_empty()
            && matches!(e.etype, "TEXT" | "MTEXT" | "MULTILEADER" | "INSERT")
            && e.text_val.chars().count() >= 2
        {
            Some(format!("{}:{}", e.etype, e.text_val))
        } else {
            None
        };
        if let Some(k) = key_opt {
            *counts.entry(k.clone()).or_insert(0) += 1;
            coords.insert(k, e.anchor_xy);
        }
    }
    let mut unique: HashMap<String, (f64, f64)> = HashMap::new();
    for (k, c) in counts {
        if c == 1 {
            if let Some(pt) = coords.remove(&k) {
                unique.insert(k, pt);
            }
        }
    }
    if unique.len() >= 2 {
        return unique;
    }

    // Secondary: unique (etype, layer) singleton entities (e.g. title frame / unique circle)
    let mut layer_counts: HashMap<String, usize> = HashMap::new();
    let mut layer_coords: HashMap<String, (f64, f64)> = HashMap::new();
    for e in ents {
        let k = format!("EL:{}|{}", e.etype, e.layer);
        *layer_counts.entry(k.clone()).or_insert(0) += 1;
        layer_coords.insert(k, e.anchor_xy);
    }
    for (k, c) in layer_counts {
        if c == 1 {
            if let Some(pt) = layer_coords.remove(&k) {
                unique.entry(k).or_insert(pt);
            }
        }
    }
    unique
}

fn entities_overall_bbox(ents: &[DiffEnt]) -> Option<(f64, f64, f64, f64)> {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for e in ents {
        x0 = x0.min(e.bbox.0);
        y0 = y0.min(e.bbox.1);
        x1 = x1.max(e.bbox.2);
        y1 = y1.max(e.bbox.3);
    }
    if x0.is_finite() && y0.is_finite() && x1 > x0 && y1 > y0 {
        Some((x0, y0, x1, y1))
    } else {
        None
    }
}

/// Each entity can supply evidence for at most one counterpart, including duplicate geometry.
/// Coincident pairs are reserved before tolerance neighbors (`match_diff_signatures`), so the
/// auto-align evidence count and the final diff share one non-transitive-safe pairing.
/// Returns `(matched_a, matched_b, pairs, coincident)`: the coincident pairs come first.
fn match_exact_diff_entities(
    ents_a: &[DiffEnt],
    ents_b: &[DiffEnt],
    eff_unchanged_tol: f64,
) -> (Vec<bool>, Vec<bool>, Vec<(usize, usize)>, usize) {
    let mut matched_a = vec![false; ents_a.len()];
    let mut matched_b = vec![false; ents_b.len()];
    let mut pair = |tolerance| {
        let matched = [matched_a.as_mut_slice(), matched_b.as_mut_slice()];
        match_diff_signatures(ents_a, ents_b, matched, tolerance, eff_unchanged_tol)
    };
    let mut pairs = pair(None);
    let coincident = pairs.len();
    if coincident < ents_a.len().min(ents_b.len()) {
        pairs.extend(pair(Some(eff_unchanged_tol)));
    }
    (matched_a, matched_b, pairs, coincident)
}

/// L-inf Hausdorff distance between two axis-aligned bounding boxes.
/// Returns `None` if any coordinate difference is non-finite (`NaN` / `±inf`), avoiding
/// chained `f64::max` silently dropping `NaN` terms (#1239).
fn bbox_bounds_dist(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> Option<f64> {
    let deltas =
        [(a.0 - b.0).abs(), (a.1 - b.1).abs(), (a.2 - b.2).abs(), (a.3 - b.3).abs()];
    if !deltas.iter().all(|d| d.is_finite()) {
        return None;
    }
    deltas.into_iter().reduce(f64::max)
}

/// Canonical order-independent key for deterministic tie-breaking across file permutations.
/// Uses geometry, type, layer, text, and quantized signature before raw file indices.
fn diff_ent_canonical_cmp(a: &DiffEnt, b: &DiffEnt) -> std::cmp::Ordering {
    a.bbox
        .0
        .total_cmp(&b.bbox.0)
        .then_with(|| a.bbox.1.total_cmp(&b.bbox.1))
        .then_with(|| a.bbox.2.total_cmp(&b.bbox.2))
        .then_with(|| a.bbox.3.total_cmp(&b.bbox.3))
        .then_with(|| a.anchor_xy.0.total_cmp(&b.anchor_xy.0))
        .then_with(|| a.anchor_xy.1.total_cmp(&b.anchor_xy.1))
        .then_with(|| a.etype.cmp(b.etype))
        .then_with(|| a.layer.cmp(&b.layer))
        .then_with(|| a.text_val.cmp(&b.text_val))
        .then_with(|| a.exact_sig.cmp(&b.exact_sig))
}

/// Maximum-cardinality matching of the bipartite graph `edges` (`(b, a)`, best first).
///
/// A greedy pass in the given edge order seeds the matching, then Kuhn's augmenting paths
/// (Berge's theorem) visit `b` vertices in first-appearance order in `edges` (not raw file-B
/// index order `0..n_b`) until none is left. When `edges` is sorted best-edge-first with
/// canonical geometric tie-breaking, both cardinality and root priority are independent of
/// file-B entity order for distinct-cost/distinct-shape inputs. This is still max-cardinality
/// with cost-ordered roots, not an exact minimum-weight LSAP (e.g. Jonker-Volgenant) when
/// edge costs cross globally. Returns the pairs as `(b, a)`.
fn max_bipartite_matching(n_b: usize, n_a: usize, edges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    // No edge, no pair. A self-diff pairs every entity in Tier 1 and brings none here: it must
    // not pay for adjacency, mates and stamps sized to the whole drawing (#1239).
    if edges.is_empty() {
        return Vec::new();
    }
    // Compressed adjacency: the A of `b` are `adj[start[b]..start[b + 1]]`, in edge order. One
    // flat list sized exactly to `edges`, with no per-B `Vec` header or growth slack: stacked
    // copies within tolerance can bring O(n²) edges.
    let mut start = vec![0usize; n_b + 1];
    for &(b, _) in edges {
        start[b + 1] += 1;
    }
    for b in 0..n_b {
        start[b + 1] += start[b];
    }
    let mut adj = vec![0usize; edges.len()];
    let mut mate_a: Vec<Option<usize>> = vec![None; n_a];
    let mut mate_b: Vec<Option<usize>> = vec![None; n_b];
    let mut root_order: Vec<usize> = Vec::new();
    {
        let mut fill = start[..n_b].to_vec();
        for &(b, a) in edges {
            if fill[b] == start[b] {
                root_order.push(b);
            }
            adj[fill[b]] = a;
            fill[b] += 1;
            if mate_b[b].is_none() && mate_a[a].is_none() {
                mate_b[b] = Some(a);
                mate_a[a] = Some(b);
            }
        }
    }
    // Explicit stack: a chain of concentric shapes can make the path as long as the drawing.
    // `seen` stamps an A with the epoch of the current matching, not with the root. A search
    // that fails has reached only matched A, and every A reachable through their mates, so no
    // later root can augment through them until the matching changes (Hungarian-tree pruning).
    // Only an augmentation opens a new epoch: a run of failing roots costs O(E) in total, not
    // O(E) each, which matters when many copies within tolerance outnumber the other side.
    let mut seen = vec![0usize; n_a];
    let mut epoch = 1usize;
    for root in root_order {
        if mate_b[root].is_some() {
            continue;
        }
        // Each frame is `(b, next position in adj)`.
        let mut stack: Vec<(usize, usize)> = vec![(root, start[root])];
        let mut path: Vec<usize> = Vec::new();
        while let Some(top) = stack.len().checked_sub(1) {
            let (b, pos) = stack[top];
            if pos == start[b + 1] {
                stack.pop();
                path.pop();
                continue;
            }
            stack[top].1 += 1;
            let a = adj[pos];
            if seen[a] == epoch {
                continue;
            }
            seen[a] = epoch;
            path.push(a);
            match mate_a[a] {
                Some(next) => stack.push((next, start[next])),
                None => {
                    for (&(b, _), &a) in stack.iter().zip(&path) {
                        mate_b[b] = Some(a);
                        mate_a[a] = Some(b);
                    }
                    epoch += 1;
                    break;
                }
            }
        }
    }
    mate_b.iter().enumerate().filter_map(|(b, a)| a.map(|a| (b, a))).collect()
}

/// A Tier 2 candidate, ranked by `bounds_d`, then `center_d`, same layer, same text. A cluster
/// of stacked copies brings O(n²) of them, so the indices are `u32` and one candidate stays at
/// the 32 bytes `main` spent on it, the bounds distance and the tolerance verdict included.
#[derive(Clone, Copy, Debug)]
struct DiffCandidate {
    bounds_d: f64,
    center_d: f64,
    b: u32,
    a: u32,
    layer_differs: bool,
    text_differs: bool,
    /// Unchanged within tolerance, judged before any pair is locked (#1239).
    within: bool,
}

const _: () = assert!(std::mem::size_of::<DiffCandidate>() == 32);

impl DiffCandidate {
    /// `(b, a)` as indices into the two entity lists.
    fn pair(&self) -> (usize, usize) {
        (self.b as usize, self.a as usize)
    }
}

/// Bytes `lock_diff_pairs_within_tol` holds at its peak: the edge list and the adjacency built
/// from it (one entry each per in-tolerance candidate), and the offsets, fill cursors, root
/// order, mates, stamps, augmenting-path `stack`/`path`, and result pairs of
/// `max_bipartite_matching`, per entity.
fn diff_matching_bytes(n_edges: usize, n_a: usize, n_b: usize) -> usize {
    use std::mem::size_of;
    let per_edge = size_of::<(usize, usize)>() + size_of::<usize>();
    // Include worst-case augmenting-path `stack` (`(b, pos)`, <= n_b) and `path` (`a`, <= n_a).
    let per_b =
        3 * size_of::<usize>() + size_of::<Option<usize>>() + 2 * size_of::<(usize, usize)>();
    let per_a = 2 * size_of::<usize>() + size_of::<Option<usize>>();
    n_edges
        .saturating_mul(per_edge)
        .saturating_add(n_b.saturating_add(1).saturating_mul(per_b))
        .saturating_add(n_a.saturating_mul(per_a))
}

/// Lock as many candidate pairs unchanged within `tol` as possible (`max_bipartite_matching`).
/// Among those, a pair that also hides the same spline frame goes first, as in
/// `match_diff_signatures`, so the order of the objects never decides which pair is named under
/// `representation_only_changes`; every pair locked here is accounted there (#987). Returns
/// `[pairs locked, pairs whose hidden frame differs]`.
///
/// One exactly sized edge list, filled in two passes (a stable partition of `cand`, which is in
/// rank order): a cluster of stacked copies can bring O(n²) candidates, so no second copy of the
/// edges is kept. The edges and the matching state are charged to `memory_budget` first, so a
/// cluster too large for the working set ends in a structured budget error instead of an OOM kill.
fn lock_diff_pairs_within_tol(
    [ents_a, ents_b]: [&[DiffEnt]; 2],
    cand: &[DiffCandidate],
    tol: f64,
    [matched_a, matched_b]: [&mut [bool]; 2],
    listed: &mut Vec<DiffItem>,
) -> Result<[usize; 2], crate::CadError> {
    let within = || cand.iter().filter(|c| c.within);
    let n_edges = within().count();
    if n_edges == 0 {
        return Ok([0, 0]);
    }
    let _budget = crate::memory_budget::reserve_typed(
        "diff Tier 2 matching",
        diff_matching_bytes(n_edges, ents_a.len(), ents_b.len()),
    )?;
    let same_frame = |c: &&DiffCandidate| {
        let (bi, ai) = c.pair();
        ents_a[ai].hidden_frame.same(&ents_b[bi].hidden_frame, tol)
    };
    let mut edges: Vec<(usize, usize)> = Vec::with_capacity(n_edges);
    edges.extend(within().filter(same_frame).map(DiffCandidate::pair));
    edges.extend(within().filter(|c| !same_frame(c)).map(DiffCandidate::pair));
    let mut counts = [0, 0];
    for (bi, ai) in max_bipartite_matching(ents_b.len(), ents_a.len(), &edges) {
        matched_a[ai] = true;
        matched_b[bi] = true;
        counts[0] += 1;
        counts[1] += note_frame_change(listed, &ents_a[ai], &ents_b[bi], tol);
    }
    Ok(counts)
}

/// Where a shape sits for the tolerance test, and how far apart, in units of `tol`, the probes
/// of two shapes that `diff_geom_within_tol` accepts can lie. That test pairs every defining
/// point of one shape (both ends of a line, every vertex, every control point, every leader
/// point) one to one with a point of the other at most `tol` away, so the means of those points
/// lie at most `tol` apart too; a circle or an arc is held to its center and text or a block to
/// its anchor the same way. A shape judged by its box moves each side by at most `tol`, so the
/// box centers lie within `√2 · tol`.
///
/// `slack` bounds how far rounding can have moved the computed `at` from the exact mean. It is
/// scaled by the largest coordinate of the points that were summed, not by `at` itself: a shape
/// centered on the origin (a symmetric outline, block-local coordinates) averages to about 0
/// while each term of the sum, and so its rounding error, is as large as its farthest point.
#[derive(Clone, Copy, Debug)]
struct DiffProbe {
    at: [f64; 2],
    reach: f64,
    slack: f64,
}

/// Rounding bound for the mean of `n` points whose coordinates are all at most `largest` in
/// magnitude. Naive summation of `n` terms errs by at most `γ_{n-1} · Σ|x_i| ≤ (n - 1) · u · n ·
/// largest` with `u = ε / 2`, and the division by `n` adds `u` relative, so each coordinate of
/// the mean is off by at most about `n · u · largest`; across two coordinates that is within
/// `(n + 1) · ε · largest`, which is doubled again for margin. Non-finite input yields a
/// non-finite slack, which rules nothing out.
fn diff_mean_slack(n: usize, largest: f64) -> f64 {
    2.0 * (n as f64 + 1.0) * f64::EPSILON * largest
}

/// `None` when the shape has no point to average; such a pair is never ruled out by its probe.
fn diff_within_probe(e: &DiffEnt) -> Option<DiffProbe> {
    fn mean(pts: impl Iterator<Item = (f64, f64)>) -> Option<DiffProbe> {
        let (mut n, mut sx, mut sy, mut largest) = (0usize, 0.0_f64, 0.0_f64, 0.0_f64);
        for (x, y) in pts {
            n += 1;
            sx += x;
            sy += y;
            // `f64::max` skips NaN; the NaN in `sx`/`sy` already keeps the pair in.
            largest = largest.max(x.abs()).max(y.abs());
        }
        (n > 0).then(|| DiffProbe {
            at: [sx / n as f64, sy / n as f64],
            reach: 1.0,
            slack: diff_mean_slack(n, largest),
        })
    }
    // A point taken as is: no sum, so only the comparison itself rounds.
    let point = |at: [f64; 2]| {
        Some(DiffProbe { at, reach: 1.0, slack: diff_mean_slack(1, at[0].abs().max(at[1].abs())) })
    };
    match &e.geom {
        DiffGeom::Line(a, b) => mean([(a[0], a[1]), (b[0], b[1])].into_iter()),
        DiffGeom::Conic(arc) => point([arc.center.0, arc.center.1]),
        DiffGeom::Polyline { pts, .. } | DiffGeom::Polygon(pts) => mean(pts.iter().map(|p| (p[0], p[1]))),
        DiffGeom::SpacePolyline { pts, .. } => mean(pts.iter().map(|p| (p[0], p[1]))),
        DiffGeom::Spline { controls, .. } => mean(controls.iter().flatten().map(|u| (u[0], u[1]))),
        DiffGeom::MultiLeader { content_at: Some(at), .. } => point(*at),
        DiffGeom::MultiLeader { content_at: None, leaders, .. } => {
            mean(leaders.iter().flatten().map(|p| (p[0], p[1])))
        }
        DiffGeom::Text { .. } | DiffGeom::Block { .. } => point([e.anchor_xy.0, e.anchor_xy.1]),
        DiffGeom::TableOrOle(_) | DiffGeom::Other => {
            let (x0, y0, x1, y1) = e.bbox;
            mean([(x0, y0), (x1, y1)].into_iter())
                .map(|p| DiffProbe { reach: std::f64::consts::SQRT_2, ..p })
        }
    }
}

/// Whether `diff_geom_within_tol` can accept the pair at all: a necessary condition, never a
/// sufficient one, so a pair it rules out needs no vertex-by-vertex or `D_n` check. A probe that
/// is not a finite number, or a shape without one, never rules a pair out.
fn diff_probes_may_match(a: Option<DiffProbe>, b: Option<DiffProbe>, tol: f64) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return true;
    };
    let apart = (a.at[0] - b.at[0]).hypot(a.at[1] - b.at[1]);
    // Each mean carries its own rounding bound, scaled by the points it summed (see
    // `DiffProbe::slack`); the relative term covers rounding in this distance and in the
    // per-point distances `diff_geom_within_tol` compares against `tol`.
    !(apart > a.reach.max(b.reach) * tol * (1.0 + 1e-9) + a.slack + b.slack)
}

fn unmatched_diff_index(
    ents_a: &[DiffEnt],
    matched_a: &[bool],
) -> RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> {
    let mut rem_a_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::new();
    for (ai, ea) in ents_a.iter().enumerate() {
        if !matched_a[ai] {
            rem_a_items.push(GeomWithData::new(
                Rectangle::from_corners([ea.bbox.0, ea.bbox.1], [ea.bbox.2, ea.bbox.3]),
                ai,
            ));
        }
    }
    RTree::bulk_load(rem_a_items)
}

/// Tier 2 candidates: every still-unmatched `(b, a)` pair of one entity type whose boxes lie
/// within `search_tol`, in rank order (bounds distance, center distance, same layer, same text,
/// then a canonical shape order, so file order never breaks a tie). A text-bearing pair whose
/// text differs must lie within `tight_text_dist` or share enough text. Each candidate records
/// whether it is unchanged within `tol`, judged before any pair is locked (#1239).
///
/// The list is counted before it is filled, so it is charged to `memory_budget` up front and
/// allocated exactly once at its final size: no growth slack, no reallocation copy, and a
/// structured budget error instead of an OOM kill when a cluster of stacked copies brings too
/// many. The full tolerance check runs only on pairs whose probes (`diff_within_probe`) allow it,
/// so candidates that are merely near each other, such as hatch lines shifted past tolerance,
/// cost O(1) each as on `main`. The returned reservation must live as long as the list.
fn collect_diff_candidates(
    [ents_a, ents_b]: [&[DiffEnt]; 2],
    [matched_a, matched_b]: [&[bool]; 2],
    search_tol: f64,
    tight_text_dist: f64,
    tol: f64,
) -> Result<(Vec<DiffCandidate>, crate::memory_budget::Reservation<'static>), crate::CadError> {
    let largest = ents_a.len().max(ents_b.len());
    if u32::try_from(largest).is_err() {
        return Err(crate::CadError::resource_memory_limit(format!(
            "diff Tier 2 indexes entities as u32; a layout with {largest} entities exceeds it"
        )));
    }
    let bbox_center_dist = |a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)| -> f64 {
        let acx = 0.5 * (a.0 + a.2);
        let acy = 0.5 * (a.1 + a.3);
        let bcx = 0.5 * (b.0 + b.2);
        let bcy = 0.5 * (b.1 + b.3);
        (acx - bcx).hypot(acy - bcy)
    };
    let tree_a = unmatched_diff_index(ents_a, matched_a);
    // One walk serves both the count and the fill, so both see exactly the same pairs.
    let visit = |emit: &mut dyn FnMut(usize, usize, f64, f64) -> Result<(), crate::CadError>| -> Result<(), crate::CadError> {
        let mut inner_ticks = 0usize;
        for (bi, eb) in ents_b.iter().enumerate() {
            if bi & 63 == 0 {
                crate::cache_version::check_cancelled_typed()?;
            }
            if matched_b[bi]
                || !(eb.bbox.0.is_finite()
                    && eb.bbox.1.is_finite()
                    && eb.bbox.2.is_finite()
                    && eb.bbox.3.is_finite())
            {
                continue;
            }
            let env = AABB::from_corners(
                [eb.bbox.0 - search_tol, eb.bbox.1 - search_tol],
                [eb.bbox.2 + search_tol, eb.bbox.3 + search_tol],
            );
            for it in tree_a.locate_in_envelope_intersecting(env) {
                inner_ticks = inner_ticks.wrapping_add(1);
                if inner_ticks & 4095 == 0 {
                    crate::cache_version::check_cancelled_typed()?;
                }
                let ai = it.data;
                let ea = &ents_a[ai];
                if matched_a[ai] || ea.etype != eb.etype {
                    continue;
                }
                let Some(bounds_d) = bbox_bounds_dist(ea.bbox, eb.bbox) else {
                    continue;
                };
                let d = bbox_center_dist(ea.bbox, eb.bbox);
                if !d.is_finite() {
                    continue;
                }
                let is_text_bearing = matches!(
                    eb.etype,
                    "TEXT" | "MTEXT" | "DIMENSION" | "MULTILEADER" | "INSERT"
                );
                if is_text_bearing && ea.text_val != eb.text_val {
                    let compat = diff_text_compat_score(&ea.text_val, &eb.text_val);
                    if d > tight_text_dist && compat < 0.25 {
                        continue;
                    }
                }
                emit(bi, ai, bounds_d, d)?;
            }
        }
        Ok(())
    };
    let mut count = 0usize;
    visit(&mut |_, _, _, _| {
        count = count.checked_add(1).ok_or_else(|| {
            crate::CadError::resource_memory_limit(
                "diff Tier 2 candidate count overflowed usize",
            )
        })?;
        Ok(())
    })?;
    if count == 0 {
        return Ok((Vec::new(), crate::memory_budget::reserve_typed("diff Tier 2 candidates", 0)?));
    }
    let probe_size = std::mem::size_of::<Option<DiffProbe>>();
    let budget = crate::memory_budget::reserve_typed(
        "diff Tier 2 candidates",
        count
            .saturating_mul(std::mem::size_of::<DiffCandidate>())
            .saturating_add(ents_a.len().saturating_add(ents_b.len()).saturating_mul(probe_size)),
    )?;
    let probes = |ents: &[DiffEnt], matched: &[bool]| -> Vec<Option<DiffProbe>> {
        ents.iter()
            .zip(matched)
            .map(|(e, &m)| if m { None } else { diff_within_probe(e) })
            .collect()
    };
    let (probe_a, probe_b) = (probes(ents_a, matched_a), probes(ents_b, matched_b));
    let mut cand_pairs: Vec<DiffCandidate> = Vec::with_capacity(count);
    visit(&mut |bi, ai, bounds_d, center_d| {
        let (ea, eb) = (&ents_a[ai], &ents_b[bi]);
        // Continuous translation-invariant R*-tree metric check (`V6-13`):
        // entities within effective Euclidean / D_n vertex tolerance are identical
        // regardless of grid-quantization rounding boundaries. Under `--auto-align`, widen the
        // true geometric tolerance to the fitted tolerance, NEVER override geometry mismatches via AABB corners alone!
        let within = diff_probes_may_match(probe_a[ai], probe_b[bi], tol)
            && diff_geom_within_tol(ea, eb, tol, true);
        cand_pairs.push(DiffCandidate {
            bounds_d,
            center_d,
            // Both fit: `largest` was checked against `u32::MAX` above.
            b: bi as u32,
            a: ai as u32,
            layer_differs: ea.layer != eb.layer,
            text_differs: ea.text_val != eb.text_val,
            within,
        });
        Ok(())
    })?;
    debug_assert_eq!(cand_pairs.len(), count);
    // The key ends on the `(b, a)` pair, unique per candidate, so the order is total and an
    // unstable sort gives the same result as a stable one without its O(n) merge buffer.
    cand_pairs.sort_unstable_by(|x, y| {
        x.bounds_d
            .total_cmp(&y.bounds_d)
            .then_with(|| x.center_d.total_cmp(&y.center_d))
            .then_with(|| x.layer_differs.cmp(&y.layer_differs))
            .then_with(|| x.text_differs.cmp(&y.text_differs))
            .then_with(|| diff_ent_canonical_cmp(&ents_b[x.b as usize], &ents_b[y.b as usize]))
            .then_with(|| diff_ent_canonical_cmp(&ents_a[x.a as usize], &ents_a[y.a as usize]))
            .then_with(|| x.b.cmp(&y.b))
            .then_with(|| x.a.cmp(&y.a))
    });
    Ok((cand_pairs, budget))
}

/// Each complete straight polyline contributes at most one independent
/// correspondence. Reserve its lines only if every drawn edge has a distinct mate.
///
/// The edges are exactly the ones `diff` itself draws: a closed polyline's closing edge
/// included, an open polyline's trailing bulge (which belongs to no edge) ignored. An edge is
/// straight by the sagitta criterion of `bulge_sagitta_within_tol`, and a zero-length edge (a
/// repeated vertex, e.g. a closed outline whose last vertex repeats its first) draws nothing,
/// so it is skipped as in Tier 3 rather than voiding the whole outline.
fn exploded_support(
    polys: &[DiffEnt], used_poly: &[bool], lines: &[DiffEnt], used_line: &mut [bool], tol: f64,
) -> usize {
    let mut candidates = polys.iter().zip(used_poly).filter_map(|(poly, &used)| {
        let DiffGeom::Polyline { pts, bulges, widths, closed } = &poly.geom else { return None };
        if used || pts.len() < 2 || pts.len() > DiffSegmentBudget::LIMIT
            || widths.iter().flatten().any(|w| w.abs() > tol)
        {
            return None;
        }
        let n = pts.len();
        let drawn = if *closed { n } else { n - 1 };
        let mut edges = Vec::with_capacity(drawn);
        for i in 0..drawn {
            let (p, q) = (pts[i], pts[(i + 1) % n]);
            if !bulge_sagitta_within_tol(p, q, bulges.get(i).copied().unwrap_or(0.), tol) {
                return None;
            }
            // A closed two-vertex polyline's straight closing edge retraces its only edge.
            let retrace = *closed && n < 3 && i + 1 == drawn;
            if !retrace
                && (p[0] - q[0]).hypot(p[1] - q[1])
                    > cad_kernel::ScaleContext::segment_zero_eps(p, q)
            {
                edges.push((p, q));
            }
        }
        (!edges.is_empty()).then_some((&poly.layer, edges))
    }).peekable();
    if candidates.peek().is_none() || !lines.iter().zip(&*used_line)
        .any(|(e, &used)| !used && matches!(e.geom, DiffGeom::Line(..)))
    {
        return 0;
    }
    let tree = unmatched_diff_index(lines, used_line);
    let mut count = 0;
    for (layer, edges) in candidates {
        let occupied = &*used_line;
        let reserved = outline::distinct_lines(edges.len(), |i| {
            let (p, q) = edges[i];
            let bounds = AABB::from_corners(
                [p[0].min(q[0]) - tol, p[1].min(q[1]) - tol],
                [p[0].max(q[0]) + tol, p[1].max(q[1]) + tol],
            );
            tree.locate_in_envelope_intersecting(bounds).filter_map(move |item| {
                let j = item.data;
                let DiffGeom::Line(a, b) = lines[j].geom else { return None };
                (!occupied[j] && &lines[j].layer == layer && same_segment(p, q, a, b, tol))
                    .then_some(j)
            })
        });
        if let Some(reserved) = reserved {
            count += 1;
            for j in reserved {
                used_line[j] = true;
            }
        }
    }
    count
}

fn same_segment(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2], tol: f64) -> bool {
    let dist = |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
    dist(a, c).max(dist(b, d)).min(dist(a, d).max(dist(b, c))) <= tol
}

/// Compare geometry across bins. A color or linetype change can be
/// reported after alignment without invalidating its spatial evidence.
/// Stream hits instead of allocating a second pair list.
fn alignment_support(
    a: &[DiffEnt], b: &[DiffEnt], tol: f64,
) -> Result<usize, crate::CadError> {
    let (mut used, mut matched_b, pairs, _) = match_exact_diff_entities(a, b, tol);
    let mut count = pairs.len();
    if count == a.len().min(b.len()) {
        return Ok(count);
    }
    drop(pairs);
    count += alignment::match_remaining(a, b, tol, &mut used, &mut matched_b)?;
    if count < a.len().min(b.len()) {
        count += exploded_support(a, &used, b, &mut matched_b, tol);
        count += exploded_support(b, &matched_b, a, &mut used, tol);
    }
    Ok(count)
}

fn improves_alignment(
    original: &[DiffEnt],
    aligned: &[DiffEnt],
    target: &[DiffEnt],
    tol: f64,
    info: &mut DiffAlignmentInfo,
) -> Result<bool, crate::CadError> {
    let baseline = alignment_support(original, target, tol)?;
    let support = alignment_support(aligned, target, tol)?;
    // A two-point similarity interpolates its defining pair exactly. Those
    // two correspondences alone cannot confirm a drawing-wide transformation.
    if support > baseline && (info.inliers != 2 || support > 2) {
        return Ok(true);
    }
    *info = DiffAlignmentInfo {
        requested: true,
        applied: false,
        method: if baseline > 0 { "already_aligned" } else { "insufficient_landmarks" }.to_string(),
        scale: 1.0,
        rotation_deg: 0.0,
        translation: [0.0, 0.0],
        inliers: 0,
        total_landmarks: info.total_landmarks,
        rms_error: 0.0,
    };
    Ok(false)
}

fn estimate_diff_alignment_ransac(
    ents_a: &[DiffEnt],
    ents_b: &[DiffEnt],
    tol: f64,
    unchanged_tol: f64,
) -> (Option<Similarity2D>, DiffAlignmentInfo) {
    let lm_a = collect_unique_landmarks(ents_a);
    let lm_b = collect_unique_landmarks(ents_b);
    let mut pairs: Vec<((f64, f64), (f64, f64))> = Vec::new();
    let mut keys: Vec<&String> = lm_a.keys().filter(|k| lm_b.contains_key(*k)).collect();
    keys.sort_unstable();
    for k in keys {
        if let (Some(&pa), Some(&pb)) = (lm_a.get(k), lm_b.get(k)) {
            pairs.push((pa, pb));
        }
    }

    let span_b = entities_overall_bbox(ents_b)
        .or_else(|| entities_overall_bbox(ents_a))
        .map(|(x0, y0, x1, y1)| (x1 - x0).max(y1 - y0))
        .unwrap_or_else(|| (tol * 100.0).max(f64::MIN_POSITIVE * 1e16));
    let inlier_tol = (span_b * 0.002)
        .max(tol * 2.0)
        .max(cad_kernel::ScaleContext::relative_span_eps(span_b, 1e-9));
    let inlier_tol_sq = inlier_tol * inlier_tol;

    let total_landmarks = pairs.len();
    if total_landmarks >= 2 {
        // Deterministic subset if huge landmark set
        let sample_idxs: Vec<usize> = if total_landmarks <= 48 {
            (0..total_landmarks).collect()
        } else {
            let step = (total_landmarks as f64) / 48.0;
            (0..48)
                .map(|i| ((i as f64 * step).floor() as usize).min(total_landmarks - 1))
                .collect()
        };

        let mut best_inliers: Vec<usize> = Vec::new();
        let mut best_err_sum = f64::INFINITY;

        for ii in 0..sample_idxs.len() {
            let i = sample_idxs[ii];
            for jj in (ii + 1)..sample_idxs.len() {
                let j = sample_idxs[jj];
                let Some(cand) =
                    Similarity2D::fit_two_pairs(pairs[i].0, pairs[i].1, pairs[j].0, pairs[j].1)
                else {
                    continue;
                };
                let mut inliers = Vec::new();
                let mut err_sum = 0.0;
                for (k, &(pa, pb)) in pairs.iter().enumerate() {
                    let tp = cand.apply_pt(pa.0, pa.1);
                    let dx = tp.0 - pb.0;
                    let dy = tp.1 - pb.1;
                    let d2 = dx * dx + dy * dy;
                    if d2 <= inlier_tol_sq {
                        inliers.push(k);
                        err_sum += d2.sqrt();
                    }
                }
                if inliers.len() > best_inliers.len()
                    || (inliers.len() == best_inliers.len() && err_sum < best_err_sum)
                {
                    best_inliers = inliers;
                    best_err_sum = err_sum;
                }
            }
        }

        let min_inliers = ((total_landmarks as f64) * 0.3).ceil().max(2.0) as usize;
        if best_inliers.len() >= min_inliers {
            let inlier_pairs: Vec<((f64, f64), (f64, f64))> =
                best_inliers.iter().map(|&idx| pairs[idx]).collect();
            if let Some((refined, rms)) = Similarity2D::fit_least_squares(&inlier_pairs) {
                let r4 = |v: f64| (v * 10000.0).round() / 10000.0;
                let r2 = |v: f64| (v * 100.0).round() / 100.0;
                let rot_deg = refined.rot_rad.to_degrees().rem_euclid(360.0);
                let rot_norm = if rot_deg > 180.0 {
                    rot_deg - 360.0
                } else {
                    rot_deg
                };
                if refined.is_near_identity(span_b, unchanged_tol) {
                    return (
                        None,
                        DiffAlignmentInfo {
                            requested: true,
                            applied: false,
                            method: "already_aligned".to_string(),
                            scale: 1.0,
                            rotation_deg: 0.0,
                            translation: [0.0, 0.0],
                            inliers: best_inliers.len(),
                            total_landmarks,
                            rms_error: r4(rms),
                        },
                    );
                }
                return (
                    Some(refined),
                    DiffAlignmentInfo {
                        requested: true,
                        applied: true,
                        method: "landmarks_ransac".to_string(),
                        scale: r4(refined.scale),
                        rotation_deg: r2(rot_norm),
                        translation: [crate::dimensions_scale::round_sig12(refined.tx), crate::dimensions_scale::round_sig12(refined.ty)],
                        inliers: best_inliers.len(),
                        total_landmarks,
                        rms_error: r4(rms),
                    },
                );
            }
        }
    }

    // BBox centroid + isotropic scale fallback (translation & pure scale when no text landmarks exist)
    if let (Some(ba), Some(bb)) = (entities_overall_bbox(ents_a), entities_overall_bbox(ents_b)) {
        let wa = ba.2 - ba.0;
        let ha = ba.3 - ba.1;
        let wb = bb.2 - bb.0;
        let hb = bb.3 - bb.1;
        let span_ab = wa.max(ha).max(wb).max(hb);
        let dim_eps = cad_kernel::ScaleContext::relative_span_eps(span_ab, 1e-9);
        let ratio_x = wb / wa.max(dim_eps);
        let ratio_y = hb / ha.max(dim_eps);
        if (ratio_x / ratio_y - 1.0).abs() < 0.05 {
            let s = 0.5 * (ratio_x + ratio_y);
            let ca = (0.5 * (ba.0 + ba.2), 0.5 * (ba.1 + ba.3));
            let cb = (0.5 * (bb.0 + bb.2), 0.5 * (bb.1 + bb.3));
            if let Some(sim) = Similarity2D::from_ab_t(s, 0.0, cb.0 - s * ca.0, cb.1 - s * ca.1) {
                let r4 = |v: f64| (v * 10000.0).round() / 10000.0;
                if sim.is_near_identity(span_b, unchanged_tol) {
                    return (
                        None,
                        DiffAlignmentInfo {
                            requested: true,
                            applied: false,
                            method: "already_aligned".to_string(),
                            scale: 1.0,
                            rotation_deg: 0.0,
                            translation: [0.0, 0.0],
                            inliers: 0,
                            total_landmarks,
                            rms_error: 0.0,
                        },
                    );
                }
                return (
                    Some(sim),
                    DiffAlignmentInfo {
                        requested: true,
                        applied: true,
                        method: "bbox_fallback".to_string(),
                        scale: r4(sim.scale),
                        rotation_deg: 0.0,
                        translation: [
                            crate::dimensions_scale::round_sig12(sim.tx),
                            crate::dimensions_scale::round_sig12(sim.ty),
                        ],
                        inliers: 0,
                        total_landmarks,
                        rms_error: 0.0,
                    },
                );
            }
        }
    }

    (
        None,
        DiffAlignmentInfo {
            requested: true,
            applied: false,
            method: "insufficient_landmarks".to_string(),
            scale: 1.0,
            rotation_deg: 0.0,
            translation: [0.0, 0.0],
            inliers: 0,
            total_landmarks,
            rms_error: 0.0,
        },
    )
}

#[inline]
fn hash_bytes(h: &mut xxhash_rust::xxh3::Xxh3, bytes: &[u8]) {
    h.update(bytes);
}

#[inline]
fn hash_i64(h: &mut xxhash_rust::xxh3::Xxh3, v: i64) {
    h.update(&v.to_le_bytes());
}

#[inline]
fn hash_str(h: &mut xxhash_rust::xxh3::Xxh3, s: &str) {
    h.update(s.as_bytes());
    h.update(&[0xff]);
}

#[inline]
fn ocs_is_mirrored_2d(normal: acadrust::types::Vector3) -> f64 {
    if cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(normal).is_mirrored_2d() {
        -1.0
    } else {
        1.0
    }
}

#[inline]
fn insert_ocs_wcs_placement(ins: &acadrust::entities::Insert) -> (f64, f64, f64, f64) {
    let mir = ocs_is_mirrored_2d(ins.normal);
    let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(
        ins.normal,
        ins.insert_point.x,
        ins.insert_point.y,
        ins.insert_point.z,
    );
    let (ux, uy) = cad_kernel::transform::ocs_to_wcs_2d(
        ins.normal,
        ins.rotation.cos(),
        ins.rotation.sin(),
        0.0,
    );
    let eff_rot = if ux.hypot(uy) < 1e-12 {
        mir * ins.rotation
    } else {
        (mir * uy).atan2(mir * ux)
    };
    (ox, oy, mir, eff_rot)
}

fn format_diff_dim_text(doc: &CadDocument, d: &acadrust::entities::Dimension) -> String {
    crate::effective_dim(doc, d, 1.0).shown_text
}

fn table_content_summary_and_hash(
    tb: &acadrust::entities::Table,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> (String, u64) {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let mut parts: Vec<String> = Vec::new();
    for row in &tb.rows {
        for cell in &row.cells {
            let txt = decode_ctx.strip_mtext(cell.text_value(), "");
            let trimmed = txt.trim();
            hash_str(&mut h, trimmed);
            if !trimmed.is_empty() && parts.len() < 16 {
                parts.push(trimmed.to_string());
            }
        }
        hash_str(&mut h, "\n");
    }
    (parts.join("|"), h.digest())
}

/// Digest of an INSERT's visible attributes. Each anchor is hashed as its WCS offset from the
/// INSERT's own WCS placement point, mapped by `q_offset` into the caller's comparison frame
/// (rotation/scale only, never translation) and quantised there. The digest therefore follows the
/// attribute's position relative to its block reference: a drawing moved as a whole keeps it,
/// while an attribute dragged away from its INSERT still changes it.
fn hash_insert_attributes(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    ins: &acadrust::entities::Insert,
    ins_eff_layer: &str,
    layer_states: &HashMap<String, crate::LayerState>,
    q_offset: impl Fn(f64, f64) -> (i64, i64),
) -> (String, u64) {
    // Cheap exit before computing the placement; same result as the visible-rows check below.
    if ins.attributes.is_empty() {
        return (String::new(), 0);
    }
    let (ins_x, ins_y, _, _) = insert_ocs_wcs_placement(ins);
    let mut rows: Vec<(String, String, String, i64, i64)> = ins
        .attributes
        .iter()
        .filter_map(|a| {
            if !cad_kernel::attrib_display_visible(a, doc.header.attribute_visibility) {
                return None;
            }
            let raw_ly = cad_kernel::effective_child_layer(&a.common.layer, ins_eff_layer, 1);
            let eff_ly = if raw_ly.is_empty() { "0" } else { raw_ly };
            if !layer_states
                .get(&eff_ly.to_ascii_lowercase())
                .map(|ls| ls.visible)
                .unwrap_or(true)
            {
                return None;
            }
            let tag = decode_ctx.decode_text(&a.tag, "").trim().to_string();
            let val = decode_ctx.extract_attrib_text(doc, a, "").trim().to_string();
            let [ax, ay] = crate::wcs_view::attrib_anchor_wcs_2d(a);
            let (qx, qy) = q_offset(ax - ins_x, ay - ins_y);
            Some((tag, val, eff_ly.to_string(), qx, qy))
        })
        .collect();
    // No attributes and no visible attributes describe the same placement.
    if rows.is_empty() {
        return (String::new(), 0);
    }
    rows.sort();
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let mut parts: Vec<String> = Vec::new();
    for (tag, val, ly, qx, qy) in &rows {
        hash_str(&mut h, tag);
        hash_str(&mut h, val);
        hash_str(&mut h, ly);
        hash_i64(&mut h, *qx);
        hash_i64(&mut h, *qy);
        if parts.len() < 12 && (!tag.is_empty() || !val.is_empty()) {
            parts.push(format!("{tag}={val}"));
        }
    }
    (parts.join(","), h.digest())
}

/// Read the canonical traversal without materializing either direction (re-exported from `cad_kernel`).
pub(crate) use cad_kernel::sort_order::canonical_traversal;

/// Dihedral group `D_n` canonical orbit hash for directed polylines with bulges `[(qx, qy, qb)]`.
/// For closed loops, computes the lexicographically minimal representative over all `2n` elements
/// (`n` forward cyclic shifts + `n` reversed cyclic shifts with strictly negated directed edge bulges).
/// For open chains, chooses the lexicographically smaller of forward vs reversed traversal.
fn hash_polyline_canonical_dn(raw: &[(i64, i64, i64)], closed: bool) -> (usize, u64) {
    hash_directed_polyline(raw, closed, &[])
}

fn hash_directed_polyline(
    raw: &[(i64, i64, i64)],
    closed: bool,
    widths: &[[i64; 2]],
) -> (usize, u64) {
    let mut verts = raw;
    if closed && verts.len() >= 2 {
        let (x, y, _) = verts[0];
        if verts.last() == Some(&(x, y, 0)) {
            verts = &verts[..verts.len() - 1];
        }
    }
    let n = verts.len();
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    if n == 0 {
        return (0, h.digest());
    }
    hash_i64(&mut h, closed as i64);
    hash_i64(&mut h, n as i64);
    let forward = |i: usize| {
        let (x, y, b) = verts[i];
        let end = !closed && i + 1 == n;
        let w = if end { [0; 2] } else { widths.get(i).copied().unwrap_or_default() };
        (x, y, if end { 0 } else { b }, w)
    };
    let reverse = |i: usize| {
        let j = if closed { (n - i) % n } else { n - 1 - i };
        let (_, _, b, [start, end]) = forward((j + n - 1) % n);
        (verts[j].0, verts[j].1, -b, [end, start])
    };
    for (x, y, b, w) in canonical_traversal(n, closed, forward, reverse) {
        hash_i64(&mut h, x);
        hash_i64(&mut h, y);
        hash_i64(&mut h, b);
        if !widths.is_empty() {
            hash_i64(&mut h, w[0]);
            hash_i64(&mut h, w[1]);
        }
    }
    (n, h.digest())
}

fn diff_widths(e: &EntityType, scale: f64) -> Vec<[f64; 2]> {
    match e {
        EntityType::LwPolyline(lp) => lp.vertices.iter().map(|v| {
            let w = if lp.constant_width != 0. {
                [lp.constant_width; 2]
            } else {
                [v.start_width, v.end_width]
            };
            w.map(|value| value * scale)
        }).collect(),
        EntityType::Polyline2D(p) => cad_kernel::entity_geom::polyline::polyline2d_curve(p).iter().map(|v| {
            let width = |w: f64, default| (if w == 0. { default } else { w }) * scale;
            [width(v.start_width, p.start_width), width(v.end_width, p.end_width)]
        }).collect(),
        _ => Vec::new(),
    }
}

fn diff_elevation(e: &EntityType) -> f64 {
    match e {
        EntityType::LwPolyline(v) => v.elevation,
        EntityType::Polyline2D(v) => v.elevation,
        _ => 0.,
    }
}

/// Resample a 2D curve polyline at `m` uniform normalized arc-length positions `s in [0, L]`.
fn resample_curve_arclen(pts: &[(f64, f64)], m: usize) -> Vec<(f64, f64)> {
    if pts.len() <= 1 || m <= 1 {
        return pts.to_vec();
    }
    let mut cum = Vec::with_capacity(pts.len());
    cum.push(0.0_f64);
    for w in pts.windows(2) {
        let d = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
        cum.push(cum.last().copied().unwrap_or(0.0) + if d.is_finite() { d } else { 0.0 });
    }
    let total = *cum.last().unwrap_or(&0.0);
    let (mut px0, mut py0, mut px1, mut py1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for &(x, y) in pts {
        if x.is_finite() && y.is_finite() {
            px0 = px0.min(x);
            py0 = py0.min(y);
            px1 = px1.max(x);
            py1 = py1.max(y);
        }
    }
    let poly_span = if px0 <= px1 && py0 <= py1 {
        (px1 - px0).max(py1 - py0)
    } else {
        0.0
    };
    let len_eps = cad_kernel::ScaleContext::relative_span_eps(poly_span, 1e-12);
    if total <= len_eps {
        return vec![pts[0]; m];
    }
    let mut out = Vec::with_capacity(m);
    let mut seg = 0usize;
    for i in 0..m {
        let target = total * (i as f64) / ((m - 1) as f64);
        while seg + 1 < cum.len() - 1 && cum[seg + 1] < target {
            seg += 1;
        }
        let s0 = cum[seg];
        let s1 = cum[seg + 1];
        let t = if s1 > s0 + len_eps {
            ((target - s0) / (s1 - s0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let p0 = pts[seg];
        let p1 = pts[seg + 1];
        out.push((p0.0 + t * (p1.0 - p0.0), p0.1 + t * (p1.1 - p0.1)));
    }
    out
}

fn dedup_closed_polygon(pts: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let close_eps = cad_kernel::ScaleContext::ring_close_eps(pts);
    let mut out: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in pts {
        if out
            .last()
            .is_none_or(|&prev| (prev[0] - p[0]).hypot(prev[1] - p[1]) > close_eps)
        {
            out.push(p);
        }
    }
    while out.len() >= 2 {
        let first = out[0];
        let last = out[out.len() - 1];
        if (first[0] - last[0]).hypot(first[1] - last[1]) <= close_eps {
            out.pop();
        } else {
            break;
        }
    }
    out
}

fn hash_polygon_canonical_dn(pts: &[[f64; 2]], q: &impl Fn(f64) -> i64) -> (usize, u64) {
    let qpts: Vec<(i64, i64, i64)> = pts.iter().map(|&[x, y]| (q(x), q(y), 0)).collect();
    hash_polyline_canonical_dn(&qpts, true)
}

/// Each vertex owns the bulge and widths of its outgoing edge. Keep the last
/// vertex of a run of duplicates, before projection or fingerprint rounding:
/// even a real arc can have coincident projected endpoints on a tilted plane.
///
/// `widths` is read from the entity ([`diff_widths`]) apart from `spec`, so it is
/// aligned to the vertices here, before both are compacted in lockstep: an absent
/// entry is a zero width, the default [`hash_directed_polyline`] already reads.
/// The result always holds exactly one width per kept vertex, the invariant the
/// [`DiffGeom::Polyline`] comparisons index by.
fn compact_diff_polyline(
    spec: &mut cad_kernel::entity_geom::polyline::PlanarPolylineSpec,
    widths: &mut Vec<[f64; 2]>,
) {
    let vertices = &mut spec.raw_vertices;
    let n = vertices.len();
    debug_assert!(
        widths.is_empty() || widths.len() == n,
        "per-vertex widths ({}) out of step with polyline vertices ({n})",
        widths.len(),
    );
    widths.resize(n, [0.; 2]);
    if n == 0 {
        return;
    }
    let first = vertices[0].0;
    let mut kept = 0;
    for i in 0..n {
        if i + 1 < n || spec.closed {
            let ((x, y), _) = vertices[i];
            let (u, v) = if i + 1 < n { vertices[i + 1].0 } else { first };
            if (x - u).hypot(y - v) <= cad_kernel::ScaleContext::segment_zero_eps([x, y], [u, v]) {
                continue;
            }
        }
        vertices[kept] = vertices[i];
        widths[kept] = widths[i];
        kept += 1;
    }
    // Preserve the position of a collapsed closed path. Neither that point
    // nor the end of an open path has a drawn outgoing edge.
    if kept == 0 || !spec.closed {
        kept = kept.max(1);
        vertices[kept - 1].1 = 0.;
        widths[kept - 1] = [0.; 2];
    }
    vertices.truncate(kept);
    widths.truncate(kept);
}

fn extract_diff_planar_polyline(
    mut spec: cad_kernel::entity_geom::polyline::PlanarPolylineSpec,
    mut widths: Vec<[f64; 2]>,
    q: &impl Fn(f64) -> i64,
    tag: &'static str,
) -> (DiffGeom, String) {
    compact_diff_polyline(&mut spec, &mut widths);
    let [a, b, c, d, _, _] = spec.plane.to_affine2d();
    let mirrored = (a * d - b * c) < 0.0;
    let mut cpts = Vec::with_capacity(spec.raw_vertices.len());
    let mut cbulges = Vec::with_capacity(spec.raw_vertices.len());
    let mut qpts = Vec::with_capacity(spec.raw_vertices.len());
    for ((vx, vy), bulge) in spec.raw_vertices {
        let (rx, ry) = spec.plane.apply_xy(vx, vy);
        let eff_b = cad_kernel::mat2d::effective_bulge(bulge, mirrored);
        cpts.push([rx, ry]);
        cbulges.push(eff_b);
        qpts.push((q(rx), q(ry), (eff_b * 100.0).round() as i64));
    }
    let (cn, h) = hash_polyline_canonical_dn(&qpts, spec.closed);
    let fp = format!("{tag}:{}:{cn}:{h:016x}", spec.closed as u8);
    let geom = DiffGeom::Polyline {
        pts: cpts,
        bulges: cbulges,
        widths,
        closed: spec.closed,
    };
    (geom, fp)
}

fn hash_planar_polyline_spec(
    spec: &cad_kernel::entity_geom::polyline::PlanarPolylineSpec,
    q: &impl Fn(f64) -> i64,
) -> Vec<(i64, i64, i64)> {
    let [a, b, c, d, _, _] = spec.plane.to_affine2d();
    let mirrored = (a * d - b * c) < 0.0;
    spec.raw_vertices
        .iter()
        .map(|&((vx, vy), bulge)| {
            let (ox, oy) = spec.plane.apply_xy(vx, vy);
            let eff_b = cad_kernel::mat2d::effective_bulge(bulge, mirrored);
            (q(ox), q(oy), (eff_b * 100.0).round() as i64)
        })
        .collect()
}

fn hash_multileader_geometry(
    ex: &crate::entity_geom::leader::ExtractedMultiLeader,
    q: &impl Fn(f64) -> i64,
) -> u64 {
    let mut mh = xxhash_rust::xxh3::Xxh3::new();
    hash_str(&mut mh, ex.geom.content_type);
    hash_str(&mut mh, &ex.text);
    if let Some(c) = ex.geom.content_at {
        hash_i64(&mut mh, 1);
        hash_i64(&mut mh, q(c[0]));
        hash_i64(&mut mh, q(c[1]));
    } else {
        hash_i64(&mut mh, 0);
    }
    hash_i64(&mut mh, ex.geom.leaders.len() as i64);
    for leader in &ex.geom.leaders {
        hash_i64(&mut mh, leader.len() as i64);
        for &[x, y] in leader {
            hash_i64(&mut mh, q(x));
            hash_i64(&mut mh, q(y));
        }
    }
    mh.digest()
}

fn hash_hatch_geometry(
    hat: &acadrust::entities::Hatch,
    world: &cad_kernel::transform::Mat4,
    q: &impl Fn(f64) -> i64,
) -> u64 {
    let mut hh = xxhash_rust::xxh3::Xxh3::new();
    hash_i64(&mut hh, hat.paths.len() as i64);
    let Some(plane) =
        cad_kernel::entity_geom::polyline::ocs_plane_matrix(world, hat.normal, hat.elevation)
    else {
        return hh.digest();
    };
    let mut path_indices = Vec::with_capacity(hat.paths.len());
    let rings = crate::project_hatch_loops(
        &hat.paths,
        &plane,
        usize::MAX,
        |_angle, n| n,
        |i| path_indices.push(i),
    );
    let geom = cad_kernel::entity_geom::hatch::extract_hatch_geometry(
        hat,
        &plane,
        &rings,
        &path_indices,
    );
    hash_i64(&mut hh, geom.boundary_loops.len() as i64);
    let mut loop_hashes: Vec<u64> = Vec::with_capacity(geom.boundary_loops.len());
    for lp in &geom.boundary_loops {
        let mut lh = xxhash_rust::xxh3::Xxh3::new();
        hash_str(&mut lh, lp.role);
        hash_i64(&mut lh, lp.closed as i64);
        for et in &lp.edge_types {
            hash_str(&mut lh, et);
        }
        let is_straight_poly = lp.bulges.is_none()
            && lp
                .edge_types
                .iter()
                .all(|&t| t == "polyline" || t == "line");
        let geom_h = if is_straight_poly {
            let mut qpts: Vec<(i64, i64, i64)> = Vec::with_capacity(lp.points.len());
            for &[x, y] in &lp.points {
                let pt = (q(x), q(y), 0);
                if qpts.last() != Some(&pt) {
                    qpts.push(pt);
                }
            }
            hash_polyline_canonical_dn(&qpts, lp.closed).1
        } else {
            let pts: Vec<(f64, f64)> = lp.points.iter().map(|&[x, y]| (x, y)).collect();
            hash_curve_samples_canonical(&pts, lp.closed, q)
        };
        hash_bytes(&mut lh, &geom_h.to_le_bytes());
        loop_hashes.push(lh.digest());
    }
    loop_hashes.sort_unstable();
    for lh in loop_hashes {
        hash_bytes(&mut hh, &lh.to_le_bytes());
    }
    hh.digest()
}

fn hash_curve_samples_canonical(
    pts: &[(f64, f64)],
    closed: bool,
    q: &impl Fn(f64) -> i64,
) -> u64 {
    let sampled = if closed {
        let mut ring = pts.to_vec();
        if let Some(&first) = ring.first() {
            ring.push(first);
        }
        let mut s = resample_curve_arclen(&ring, 17);
        if s.len() > 1 {
            s.pop();
        }
        s
    } else {
        resample_curve_arclen(pts, 17)
    };
    let qpts: Vec<(i64, i64, i64)> = sampled.into_iter().map(|(x, y)| (q(x), q(y), 0)).collect();
    hash_polyline_canonical_dn(&qpts, closed).1
}

#[derive(Clone, Copy)]
struct CachedBlockDigest {
    digest: u64,
    has_content: bool,
    subtree_inserts: usize,
    /// The hidden spline frames in the block, apart from what it shows; 0 for none.
    frames: u64,
}

struct BlockDigests {
    hashes: HashMap<(String, String), CachedBlockDigest>,
    unresolved_curves: usize,
    step_budget: usize,
    /// Resolves the dynamic definition of every INSERT of the one drawing hashed.
    dynamic_blocks: cad_kernel::DynamicBlockIndex,
}

impl BlockDigests {
    /// The effective (dynamic-definition) block name of an INSERT of the drawing hashed.
    fn effective_block(&self, doc: &CadDocument, ins: &acadrust::entities::Insert) -> String {
        crate::resolve_effective_block_name_in(doc, ins, Some(&self.dynamic_blocks)).0
    }
}

impl Default for BlockDigests {
    fn default() -> Self {
        Self {
            hashes: HashMap::new(),
            unresolved_curves: 0,
            step_budget: 65_536,
            dynamic_blocks: cad_kernel::DynamicBlockIndex::default(),
        }
    }
}

impl BlockDigests {
    #[inline]
    // A layer-zero child inherits this particular instance's effective layer.
    fn key(block_name: &str, parent_layer: &str) -> (String, String) {
        let p = if parent_layer.is_empty() { "0" } else { parent_layer };
        (block_name.to_ascii_lowercase(), p.to_ascii_lowercase())
    }

    // Only complete traversals enter the cache. An OFF placement with no
    // visible contents must not become a change just because it moved.
    // Attributes follow the same $ATTMODE rule as the layout (#1482).
    fn empty_off_insert(
        &self,
        doc: &CadDocument,
        ins: &acadrust::entities::Insert,
        layer: &str,
        states: &HashMap<String, crate::LayerState>,
    ) -> bool {
        self.hashes.get(&Self::key(&ins.block_name, layer)).is_some_and(|c| !c.has_content)
            && !ins.attributes.iter().any(|a| {
                let raw = cad_kernel::effective_child_layer(&a.common.layer, layer, 1);
                let effective = if raw.is_empty() { "0" } else { raw };
                cad_kernel::attrib_display_visible(a, doc.header.attribute_visibility)
                    && !states.get(&effective.to_ascii_lowercase())
                        .is_some_and(cad_kernel::expander::layer_hides_leaf)
            })
    }

    // A hidden top-level INSERT still shows its children on ON layers unless it is
    // frozen, suppressed, or OFF with nothing visible left.
    fn hides_top_level(
        &self,
        doc: &CadDocument,
        e: &EntityType,
        states: &HashMap<String, crate::LayerState>,
    ) -> bool {
        !entity_is_visible(e, states)
            && cad_kernel::as_insert(e).is_none_or(|ins| {
                crate::doc_loader::entity_blocks_container(e, states)
                    || self.empty_off_insert(doc, ins, &ins.common.layer, states)
            })
    }
}

// Compare every normalized Bezier control, not a fixed set of display
// stations. Reversing the entire traversal preserves the same geometry.
fn spline_digest(controls: &crate::curves::SplineControls, q: impl Fn(f64) -> i64) -> u64 {
    let directed = |reverse: bool| {
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        for i in 0..controls.len() {
            let part = &controls[if reverse { controls.len() - 1 - i } else { i }];
            hash_i64(&mut h, part.len() as i64);
            for j in 0..part.len() {
                let [x, y, z, weight] = part[if reverse { part.len() - 1 - j } else { j }];
                for v in [x, y, z] {
                    hash_i64(&mut h, q(v));
                }
                // Weights are dimensionless and normalized per span.
                hash_i64(&mut h, (weight * 1e14).round() as i64);
            }
        }
        h.digest()
    };
    directed(false).min(directed(true))
}

#[allow(clippy::too_many_arguments)]
fn hash_entity_local_content(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    e: &EntityType,
    eff_layer: &str,
    layer_states: &HashMap<String, crate::LayerState>,
    cache: &mut BlockDigests,
    stack: &mut Vec<String>,
    q_step: f64,
    max_sub_inserts: &mut usize,
    incomplete: &mut bool,
) -> u64 {
    let q = |v: f64| quantize(v, q_step);
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    hash_str(&mut h, dxftype_name(e));
    hash_str(&mut h, eff_layer);
    let color = e.common().color;
    let code = color.index().map(i64::from)
        .unwrap_or_else(|| 0x1000000 + i64::from(color.to_true_color_value().unwrap_or_default()));
    hash_i64(&mut h, code);
    let own = OwnProperties::of(doc, e.common());
    hash_str(&mut h, &own.linetype.to_ascii_lowercase());
    own.lineweight.hash(&mut h);
    hash_i64(&mut h, q(crate::geometry_core::extrusion_thickness(e)));
    hash_i64(&mut h, q(diff_elevation(e)));
    if let Some(key) = crate::presentation::digest(doc, e, 1., q_step) {
        hash_bytes(&mut h, &key.to_le_bytes());
    }
    match e {
        EntityType::Line(ln) => {
            if let Some(ex) =
                cad_kernel::entity_geom::polyline::extract_line(ln, &cad_kernel::transform::Mat4::IDENTITY)
            {
                let a = (q(ex.start[0]), q(ex.start[1]));
                let b = (q(ex.end[0]), q(ex.end[1]));
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                hash_i64(&mut h, lo.0);
                hash_i64(&mut h, lo.1);
                hash_i64(&mut h, hi.0);
                hash_i64(&mut h, hi.1);
            }
        }
        EntityType::Circle(_) => {
            if let Some(conic) =
                cad_kernel::entity_geom::conic::extract_conic(e, &cad_kernel::transform::Mat4::IDENTITY)
            {
                let arc = conic.arc;
                for v in [arc.center, arc.u, arc.v] {
                    hash_i64(&mut h, q(v.0));
                    hash_i64(&mut h, q(v.1));
                }
            }
        }
        EntityType::Arc(_) => {
            if let Some(conic) =
                cad_kernel::entity_geom::conic::extract_conic(e, &cad_kernel::transform::Mat4::IDENTITY)
            {
                let arc = conic.arc;
                hash_i64(&mut h, i64::from(arc.full()));
                for v in [
                    arc.center,
                    arc.u,
                    arc.v,
                    arc.point(arc.start),
                    arc.point(arc.start + arc.sweep * 0.5),
                    arc.point(arc.start + arc.sweep),
                ] {
                    hash_i64(&mut h, q(v.0));
                    hash_i64(&mut h, q(v.1));
                }
            }
        }
        EntityType::LwPolyline(_) | EntityType::Polyline2D(_) => {
            let spec = match e {
                EntityType::LwPolyline(lp) => cad_kernel::entity_geom::polyline::extract_lwpolyline_plane(
                    lp,
                    &cad_kernel::transform::Mat4::IDENTITY,
                ),
                EntityType::Polyline2D(p2) => cad_kernel::entity_geom::polyline::extract_polyline2d_plane(
                    p2,
                    &cad_kernel::transform::Mat4::IDENTITY,
                ),
                _ => None,
            };
            if let Some(mut spec) = spec {
                let mut widths = diff_widths(e, 1.);
                compact_diff_polyline(&mut spec, &mut widths);
                let qpts = hash_planar_polyline_spec(&spec, &q);
                let widths: Vec<_> = widths.into_iter().map(|w| w.map(q)).collect();
                let ph = hash_directed_polyline(&qpts, spec.closed, &widths).1;
                hash_bytes(&mut h, &ph.to_le_bytes());
            }
        }
        EntityType::Polyline3D(p) => {
            let pts = space_points(p, |v| [v.x, v.y, v.z]);
            hash_bytes(&mut h, &space_digest(&pts, p.flags.closed, &q).to_le_bytes());
        }
        EntityType::Spline(sp) => {
            if let Ok(controls) = crate::curves::spline_controls(sp, std::convert::identity) {
                hash_i64(&mut h, if sp.control_points.is_empty() { 3 } else { sp.degree.into() });
                hash_i64(&mut h, crate::curves::spline_closed(sp, controls.len()).into());
                hash_bytes(&mut h, &spline_digest(&controls, q).to_le_bytes());
            } else {
                cache.unresolved_curves += 1;
            }
        }
        EntityType::Ellipse(_) => {
            if let Some(conic) =
                cad_kernel::entity_geom::conic::extract_conic(e, &cad_kernel::transform::Mat4::IDENTITY)
            {
                let arc = conic.arc;
                let open = !arc.full();
                let pts: Vec<(f64, f64)> = arc.samples(16 - usize::from(open), open).collect();
                let eh = hash_curve_samples_canonical(&pts, !open, &q);
                hash_bytes(&mut h, &eh.to_le_bytes());
            }
        }
        EntityType::Solid(_) | EntityType::Wipeout(_) => {
            let poly = match e {
                EntityType::Solid(so) => cad_kernel::entity_geom::solid_mask::extract_solid(
                    so,
                    &cad_kernel::transform::Mat4::IDENTITY,
                ),
                EntityType::Wipeout(w) => cad_kernel::entity_geom::solid_mask::extract_wipeout(
                    w,
                    &cad_kernel::transform::Mat4::IDENTITY,
                ),
                _ => None,
            };
            if let Some(poly) = poly {
                let pts = dedup_closed_polygon(&poly.points);
                let (_, ph) = hash_polygon_canonical_dn(&pts, &q);
                hash_bytes(&mut h, &ph.to_le_bytes());
            }
        }
        EntityType::Text(t) => {
            let [ox, oy] = crate::wcs_view::text_visual_anchor_wcs(t);
            hash_i64(&mut h, q(ox));
            hash_i64(&mut h, q(oy));
            hash_i64(&mut h, q(t.height));
            hash_i64(&mut h, (t.rotation.sin() * 1e9).round() as i64);
            hash_i64(&mut h, (t.rotation.cos() * 1e9).round() as i64);
            hash_str(&mut h, decode_ctx.decode_text(&t.value, "").trim());
        }
        EntityType::MText(m) => {
            hash_i64(&mut h, q(m.insertion_point.x));
            hash_i64(&mut h, q(m.insertion_point.y));
            hash_i64(&mut h, q(m.height));
            let rotation = cad_scene_ir::mtext_layout::mtext_rotation(m);
            hash_i64(&mut h, (rotation.sin() * 1e9).round() as i64);
            hash_i64(&mut h, (rotation.cos() * 1e9).round() as i64);
            hash_str(&mut h, &decode_ctx.strip_mtext(&m.value, ""));
        }
        EntityType::Dimension(d) => {
            let eff = crate::effective_dim(doc, d, 1.0);
            hash_i64(&mut h, q(eff.shown_numeric));
            hash_str(&mut h, &eff.shown_text);
        }
        EntityType::Table(tb) => {
            hash_i64(&mut h, q(tb.insertion_point.x));
            hash_i64(&mut h, q(tb.insertion_point.y));
            let (_s, th) = table_content_summary_and_hash(tb, decode_ctx);
            hash_bytes(&mut h, &th.to_le_bytes());
        }
        other if cad_kernel::is_insert(other) => {
            if let Some(ins) = cad_kernel::as_insert(other) {
                let (sub_h, sub_depth, sub_inc) = compute_block_hash_rec(
                    doc,
                    decode_ctx,
                    &ins.block_name,
                    eff_layer,
                    layer_states,
                    cache,
                    stack,
                    q_step,
                );
                *max_sub_inserts = (*max_sub_inserts).max(1 + sub_depth);
                *incomplete |= sub_inc;
                let q_att = att_offset_quantizer(None, None, q_step);
                let (_att_sum, att_h) =
                    hash_insert_attributes(doc, decode_ctx, ins, eff_layer, layer_states, q_att);
                let eff_block = cache.effective_block(doc, ins);
                let (ox, oy, mir, eff_rot) = insert_ocs_wcs_placement(ins);
                hash_str(&mut h, &decode_ctx.decode_text(&eff_block, ""));
                hash_bytes(&mut h, &sub_h.to_le_bytes());
                hash_bytes(&mut h, &att_h.to_le_bytes());
                hash_i64(&mut h, q(ox));
                hash_i64(&mut h, q(oy));
                hash_i64(&mut h, (mir * ins.x_scale() * 100.0).round() as i64);
                hash_i64(&mut h, (ins.y_scale() * 100.0).round() as i64);
                hash_i64(
                    &mut h,
                    (eff_rot.to_degrees().rem_euclid(360.0) * 10.0).round() as i64,
                );
                hash_i64(&mut h, ins.row_count.max(1) as i64);
                hash_i64(&mut h, ins.column_count.max(1) as i64);
                hash_i64(&mut h, (ins.row_spacing * 100.0).round() as i64);
                hash_i64(&mut h, (ins.column_spacing * 100.0).round() as i64);
            }
        }
        EntityType::MultiLeader(ml) => {
            if let Some(ex) = crate::entity_geom::leader::extract_multileader(
                ml,
                decode_ctx,
                1.0,
                |x, y| (x, y),
            ) {
                let mh = hash_multileader_geometry(&ex, &q);
                hash_bytes(&mut h, &mh.to_le_bytes());
            }
        }
        EntityType::Tolerance(tol) => {
            hash_str(&mut h, &decode_ctx.strip_tolerance(&tol.text));
            hash_i64(&mut h, q(tol.insertion_point.x));
            hash_i64(&mut h, q(tol.insertion_point.y));
            hash_i64(&mut h, (tol.direction.x * 1000.0).round() as i64);
            hash_i64(&mut h, (tol.direction.y * 1000.0).round() as i64);
        }
        EntityType::Ole2Frame(ole) => {
            let (_s, oh) =
                crate::advanced_tables::ole_content_summary_and_hash_with_ctx(ole, decode_ctx);
            hash_bytes(&mut h, &oh.to_le_bytes());
        }
        EntityType::Hatch(hat) => {
            let hh = hash_hatch_geometry(hat, &cad_kernel::transform::Mat4::IDENTITY, &q);
            hash_bytes(&mut h, &hh.to_le_bytes());
        }
        _ => {
            if let Some((x0, y0, x1, y1)) =
                entity_bbox_rotated(doc, e, &HashMap::new(), 1.0, 0.0, false)
            {
                hash_i64(&mut h, q(x0));
                hash_i64(&mut h, q(y0));
                hash_i64(&mut h, q(x1));
                hash_i64(&mut h, q(y1));
            }
        }
    }
    h.digest()
}

fn compute_block_hash_rec(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    block_name: &str,
    parent_layer: &str,
    layer_states: &HashMap<String, crate::LayerState>,
    cache: &mut BlockDigests,
    stack: &mut Vec<String>,
    q_step: f64,
) -> (u64, usize, bool) {
    let depth = stack.len();
    if cad_kernel::check_block_expand(depth, block_name, stack)
        != cad_kernel::BlockExpandGuard::Allow
    {
        return (xxhash_rust::xxh3::Xxh3::new().digest(), 0, true);
    }
    let cache_key = BlockDigests::key(block_name, parent_layer);
    if let Some(&cached) = cache.hashes.get(&cache_key) {
        if depth.saturating_add(cached.subtree_inserts) < crate::MAX_BLOCK_DEPTH {
            return (cached.digest, cached.subtree_inserts, false);
        }
    }
    if cache.step_budget == 0 {
        return (xxhash_rust::xxh3::Xxh3::new().digest(), 0, true);
    }
    cache.step_budget -= 1;

    let Some(br) = cad_kernel::resolve_block_record(doc, block_name) else {
        return (0, 0, false);
    };
    let eff_parent = if parent_layer.is_empty() { "0" } else { parent_layer };
    stack.push(block_name.to_string());
    let child_depth = stack.len();
    let mut item_hashes: Vec<u64> = Vec::with_capacity(br.entity_handles.len());
    let mut frames = Vec::new();
    let mut max_sub_inserts = 0usize;
    let mut incomplete = false;
    for &bh in &br.entity_handles {
        if let Some(be) = doc.get_entity(bh) {
            if be.common().invisible {
                continue;
            }
            let raw_ly =
                cad_kernel::effective_child_layer(&be.common().layer, eff_parent, child_depth);
            let eff_ly = if raw_ly.is_empty() { "0" } else { raw_ly };
            let state = layer_states.get(&eff_ly.to_ascii_lowercase());
            let insert = cad_kernel::as_insert(be);
            let blocked = if insert.is_some() {
                state.is_some_and(cad_kernel::expander::layer_blocks_container)
            } else {
                state.is_some_and(cad_kernel::expander::layer_hides_leaf)
            };
            if !blocked {
                let digest = hash_entity_local_content(
                    doc,
                    decode_ctx,
                    be,
                    eff_ly,
                    layer_states,
                    cache,
                    stack,
                    q_step,
                    &mut max_sub_inserts,
                    &mut incomplete,
                );
                if state.is_some_and(|ls| ls.off)
                    && insert.is_some_and(|ins| cache.empty_off_insert(doc, ins, eff_ly, layer_states))
                {
                    continue;
                }
                item_hashes.push(digest);
                frames.extend(hidden_frame::block_child_frame(be, eff_ly, cache, q_step));
            }
        }
    }
    stack.pop();
    item_hashes.sort_unstable();
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let bp = cad_kernel::block_base_point(doc, block_name);
    let q = |v: f64| quantize(v, q_step);
    hash_i64(&mut h, q(bp.x));
    hash_i64(&mut h, q(bp.y));
    hash_i64(&mut h, item_hashes.len() as i64);
    let has_content = !item_hashes.is_empty();
    for ih in item_hashes {
        hash_bytes(&mut h, &ih.to_le_bytes());
    }
    let digest = h.digest();
    if !incomplete {
        cache.hashes.insert(
            cache_key,
            CachedBlockDigest {
                digest,
                has_content,
                subtree_inserts: max_sub_inserts,
                frames: hidden_frame::combine_frames(frames),
            },
        );
    }
    (digest, max_sub_inserts, incomplete)
}

fn compute_block_content_hashes_for_ents(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    ents: &[&EntityType],
    layer_states: &HashMap<String, crate::LayerState>,
    q_step: f64,
) -> BlockDigests {
    let mut cache = BlockDigests::default();
    let mut stack = Vec::new();
    for &e in ents {
        if let Some(ins) = cad_kernel::as_insert(e) {
            if !crate::doc_loader::entity_blocks_container(e, layer_states) {
                let raw_ly = cad_kernel::effective_child_layer(&ins.common.layer, "", 0);
                let eff_ly = if raw_ly.is_empty() { "0" } else { raw_ly };
                compute_block_hash_rec(
                    doc,
                    decode_ctx,
                    &ins.block_name,
                    eff_ly,
                    layer_states,
                    &mut cache,
                    &mut stack,
                    q_step,
                );
            }
        }
    }
    cache
}

/// The layouts one `diff` request compares, one per revision.
#[derive(Debug)]
struct DiffLayouts {
    a: String,
    b: String,
    reason: String,
    active_layout_per_tilemode: Option<String>,
}

/// `diff` chooses its layout with the measure/audit rule (`resolve_measure_layout_with_reason`,
/// Scheme A): `auto` compares Model whenever Model holds visible entities, so an edit to model
/// geometry of a drawing saved on a sheet tab is compared instead of the sheet's top-level
/// VIEWPORT / title block (#1351). Both revisions compare the same space: when only one has a
/// non-empty Model, the other compares its (empty) Model too, so erasing or first drawing every
/// model entity is reported rather than one revision's Model being compared with the other's sheet.
/// An explicit `--layout` resolves to that layout in each revision. `measure_*` are the
/// `(layout, reason, active_layout_per_tilemode)` that rule gives for each revision.
fn pick_diff_layouts(
    doc_a: &CadDocument,
    doc_b: &CadDocument,
    measure_a: (String, String, Option<String>),
    measure_b: (String, String, Option<String>),
) -> DiffLayouts {
    const MODEL: &str = "measure_defaults_to_model_space";
    let ((raw_a, reason_a, _), (raw_b, reason_b, active_b)) = (measure_a, measure_b);
    if reason_a != MODEL && reason_b != MODEL {
        return DiffLayouts {
            a: raw_a,
            b: raw_b,
            reason: reason_b,
            active_layout_per_tilemode: active_b,
        };
    }
    let model_of = |doc: &CadDocument, resolved: String, reason: &str| {
        if reason == MODEL {
            return resolved;
        }
        crate::collect_layouts(doc)
            .into_iter()
            .map(|(name, _)| name)
            .find(|name| crate::is_model_layout(doc, name))
            .unwrap_or(resolved)
    };
    DiffLayouts {
        a: model_of(doc_a, raw_a, &reason_a),
        b: model_of(doc_b, raw_b, &reason_b),
        reason: MODEL.to_string(),
        active_layout_per_tilemode: active_b,
    }
}

fn probe_diff_scale_ctx(
    doc: &CadDocument,
    layout_arg: &str,
) -> Result<crate::DrawingScaleContext, String> {
    let layer_states = build_layer_states(doc);
    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let (_raw_layout, _br_h, ents, _) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    Ok(crate::DrawingScaleContext::from_doc_and_ents(
        doc,
        &ents,
        &layer_states,
        &blk_bboxes,
    ))
}

/// The one quantisation step every diff digest uses, so coordinates and offsets bin alike.
#[inline]
fn quantize(v: f64, q_step: f64) -> i64 {
    (v * q_step).round() as i64
}

/// Quantised ATTRIB offsets in the diff comparison frame: the linear part of the UCS de-rotation
/// followed by the alignment similarity (the same frame `apply_r` maps points into), without
/// their translation, so an offset is unaffected by where the drawing sits.
fn att_offset_quantizer(
    ucs: Option<(f64, f64)>,
    align: Option<Similarity2D>,
    q_step: f64,
) -> impl Fn(f64, f64) -> (i64, i64) + Copy {
    move |dx, dy| {
        let (rx, ry) = match ucs {
            Some((cos_a, sin_a)) => rot_xy(dx, dy, cos_a, sin_a),
            None => (dx, dy),
        };
        let (x, y) = align.map_or((rx, ry), |sim| sim.apply_vec(rx, ry));
        (quantize(x, q_step), quantize(y, q_step))
    }
}

/// Box `e` for the diff under the whole turn `(cos, sin)` (UCS, then alignment), then apply the
/// alignment's scale and shift, which carry an axis-aligned box exactly. Boxing the unturned box
/// again after a non-right-angle turn would grow it by up to √2 (#1723).
fn turned_diff_bbox(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    layer_states: &HashMap<String, crate::LayerState>,
    (cos, sin, rot): (f64, f64, bool),
    (scale, tx, ty): (f64, f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let bb = entity_bbox_rotated_indexed_with_layers(doc, e, blk_bboxes, Some(layer_states), None, cos, sin, rot)?;
    Some((scale * bb.0 + tx, scale * bb.1 + ty, scale * bb.2 + tx, scale * bb.3 + ty))
}

fn extract_diff_entities_aligned(
    doc: &CadDocument,
    source_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    align: Option<Similarity2D>,
    q_step: f64,
) -> Result<(String, Vec<DiffEnt>, crate::DrawingScaleContext, usize), String> {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, source_path);
    let layer_states = build_layer_states(doc);
    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let blk_hashes =
        compute_block_content_hashes_for_ents(doc, &decode_ctx, &ents, &layer_states, q_step);
    let scale_ctx = crate::DrawingScaleContext::from_doc_and_ents(doc, &ents, &layer_states, &blk_bboxes);
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let mut out = Vec::with_capacity(ents.len());
    let mut unresolved = blk_hashes.unresolved_curves;
    let align_scale = align.map(|s| s.scale).unwrap_or(1.0);
    let align_rot = align.map(|s| s.rot_rad).unwrap_or(0.0);
    let world_rot = if do_rot { rad } else { 0.0 } + align_rot;
    let (ws, wc) = world_rot.sin_cos();
    let (wtx, wty) = align.map(|s| (s.tx, s.ty)).unwrap_or((0.0, 0.0));
    let world_mat = cad_kernel::transform::Mat4::from_affine2d([
        align_scale * wc,
        -align_scale * ws,
        align_scale * ws,
        align_scale * wc,
        wtx,
        wty,
    ]);
    let apply_r = |x: f64, y: f64| -> (f64, f64) {
        let (rx, ry) = if do_rot {
            rot_xy(x, y, cos_a, sin_a)
        } else {
            (x, y)
        };
        match align {
            Some(sim) => sim.apply_pt(rx, ry),
            None => (rx, ry),
        }
    };

    let q = |v: f64| quantize(v, q_step);
    let q_att = att_offset_quantizer(do_rot.then_some((cos_a, sin_a)), align, q_step);
    let bb_turn = (wc, ws, do_rot || align.is_some());
    for &e in &ents {
        if blk_hashes.hides_top_level(doc, e, &layer_states) {
            continue;
        }
        let Some(bb) = turned_diff_bbox(doc, e, &blk_bboxes, &layer_states, bb_turn, (align_scale, wtx, wty)) else {
            if matches!(e, EntityType::Spline(_) | EntityType::Arc(_) | EntityType::Circle(_) | EntityType::Ellipse(_)) {
                unresolved += 1;
            }
            continue;
        };
        let dt = dxftype_name(e);
        let raw_ly = cad_kernel::effective_child_layer(&e.common().layer, "", 0);
        let ly = if raw_ly.is_empty() {
            "0".to_string()
        } else {
            raw_ly.to_string()
        };
        let h_hex = format!("{:X}", e.common().handle.value());
        let mut table_hash_opt: Option<u64> = None;
        let mut mleader_opt: Option<crate::entity_geom::leader::ExtractedMultiLeader> = None;
        let txt = match e {
            EntityType::Text(t) => decode_ctx.decode_text(&t.value, "").trim().to_string(),
            EntityType::MText(m) => decode_ctx.strip_mtext(&m.value, ""),
            EntityType::Dimension(d) => format_diff_dim_text(doc, d),
            other if cad_kernel::is_insert(other) => {
                if let Some(ins) = cad_kernel::as_insert(other) {
                    let bname = decode_ctx.decode_text(&ins.block_name, "");
                    let (att_s, _) =
                        hash_insert_attributes(doc, &decode_ctx, ins, &ly, &layer_states, q_att);
                    if att_s.is_empty() {
                        bname
                    } else {
                        format!("{bname} [{att_s}]")
                    }
                } else {
                    String::new()
                }
            }
            EntityType::MultiLeader(ml) => {
                mleader_opt = crate::entity_geom::leader::extract_multileader(
                    ml,
                    &decode_ctx,
                    align_scale,
                    &apply_r,
                );
                mleader_opt
                    .as_ref()
                    .map(|ex| ex.text.clone())
                    .unwrap_or_else(|| decode_ctx.strip_mtext(&ml.context.text_string, ""))
            }
            EntityType::Tolerance(tol) => decode_ctx.strip_tolerance(&tol.text),
            EntityType::Ole2Frame(ole) => {
                let (summary, oh) =
                    crate::advanced_tables::ole_content_summary_and_hash_with_ctx(ole, &decode_ctx);
                table_hash_opt = Some(oh);
                summary
            }
            EntityType::Table(tb) => {
                let (summary, th) = table_content_summary_and_hash(tb, &decode_ctx);
                table_hash_opt = Some(th);
                summary
            }
            _ => String::new(),
        };
        let anchor_xy = match e {
            EntityType::Text(t) => {
                let [ox, oy] = crate::wcs_view::text_visual_anchor_wcs(t);
                apply_r(ox, oy)
            }
            EntityType::MText(m) => apply_r(m.insertion_point.x, m.insertion_point.y),
            EntityType::Circle(c) => {
                world_mat.apply_ocs_xy(c.normal, c.center.x, c.center.y, c.center.z)
            }
            EntityType::Arc(a) => {
                world_mat.apply_ocs_xy(a.normal, a.center.x, a.center.y, a.center.z)
            }
            other => {
                if let Some(ins) = cad_kernel::as_insert(other) {
                    world_mat.apply_ocs_xy(
                        ins.normal,
                        ins.insert_point.x,
                        ins.insert_point.y,
                        ins.insert_point.z,
                    )
                } else {
                    (0.5 * (bb.0 + bb.2), 0.5 * (bb.1 + bb.3))
                }
            }
        };
        let mut cont_geom = DiffGeom::Other;
        let presentation = crate::presentation::digest(doc, e, align_scale, q_step);
        let geom_fp = match e {
            EntityType::Line(ln) => {
                let Some(ex) = cad_kernel::entity_geom::polyline::extract_line(ln, &world_mat)
                else {
                    continue;
                };
                cont_geom = DiffGeom::Line(ex.start, ex.end);
                let a = (q(ex.start[0]), q(ex.start[1]));
                let b = (q(ex.end[0]), q(ex.end[1]));
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                format!("L:{},{}_{},{}", lo.0, lo.1, hi.0, hi.1)
            }
            EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => {
                let Some(conic) = cad_kernel::entity_geom::conic::extract_conic(e, &world_mat)
                else {
                    unresolved += 1;
                    continue;
                };
                cont_geom = DiffGeom::Conic(conic.arc);
                format!("CO:{},{},{},{}", q(bb.0), q(bb.1), q(bb.2), q(bb.3))
            }
            EntityType::LwPolyline(_) | EntityType::Polyline2D(_) => {
                let (tag, spec) = match e {
                    EntityType::LwPolyline(lp) => (
                        "P",
                        cad_kernel::entity_geom::polyline::extract_lwpolyline_plane(lp, &world_mat),
                    ),
                    EntityType::Polyline2D(p2) => (
                        "P2",
                        cad_kernel::entity_geom::polyline::extract_polyline2d_plane(p2, &world_mat),
                    ),
                    _ => continue,
                };
                let Some(spec) = spec else {
                    continue;
                };
                let (geom, fp) =
                    extract_diff_planar_polyline(spec, diff_widths(e, align_scale), &q, tag);
                cont_geom = geom;
                fp
            }
            EntityType::Solid(_) | EntityType::Wipeout(_) => {
                let (tag, poly) = match e {
                    EntityType::Solid(so) => (
                        "SO",
                        cad_kernel::entity_geom::solid_mask::extract_solid(so, &world_mat),
                    ),
                    EntityType::Wipeout(w) => (
                        "WO",
                        cad_kernel::entity_geom::solid_mask::extract_wipeout(w, &world_mat),
                    ),
                    _ => ("B", None),
                };
                if let Some(poly) = poly {
                    let pts = dedup_closed_polygon(&poly.points);
                    let (cn, h) = hash_polygon_canonical_dn(&pts, &q);
                    cont_geom = DiffGeom::Polygon(pts);
                    format!("{tag}:{cn}:{h:016x}")
                } else {
                    format!("B:{},{},{},{}", q(bb.0), q(bb.1), q(bb.2), q(bb.3))
                }
            }
            EntityType::Polyline3D(p) => {
                let (geom, fp) = diff_space_polyline(p, |v| {
                    let (x, y) = apply_r(v.x, v.y);
                    [x, y, v.z * align_scale]
                }, &q);
                cont_geom = geom;
                fp
            }
            EntityType::Spline(sp) => {
                let controls = crate::curves::spline_controls(sp, |p| {
                    let (x, y) = apply_r(p.x, p.y);
                    acadrust::Vector3::new(x, y, p.z * align_scale)
                });
                let Ok(controls) = controls else {
                    unresolved += 1;
                    continue;
                };
                cont_geom = DiffGeom::Spline {
                    closed: crate::curves::spline_closed(sp, controls.len()),
                    controls,
                    degree: if sp.control_points.is_empty() { 3 } else { sp.degree },
                };
                format!("SP:{},{},{},{}", q(bb.0), q(bb.1), q(bb.2), q(bb.3))
            }
            EntityType::Text(t) => {
                let rotation = crate::scene_ir::effective_text_rotation_wcs_rad(
                    &crate::scene_ir::SceneMat2D::identity(),
                    t.normal,
                    t.rotation,
                );
                cont_geom = DiffGeom::Text {
                    height: t.height * align_scale, rotation, aligned_rotation: rotation + align_rot,
                };
                format!("TX:{},{}", q(anchor_xy.0), q(anchor_xy.1))
            }
            EntityType::MText(t) => {
                let rotation = cad_scene_ir::mtext_layout::mtext_rotation(t);
                cont_geom = DiffGeom::Text {
                    height: t.height * align_scale, rotation, aligned_rotation: rotation + align_rot,
                };
                format!("MT:{},{}", q(anchor_xy.0), q(anchor_xy.1))
            }
            EntityType::Dimension(d) => {
                format!(
                    "D:{},{},{},{}:{}",
                    q(bb.0),
                    q(bb.1),
                    q(bb.2),
                    q(bb.3),
                    q(d.measurement() * align_scale)
                )
            }
            EntityType::Table(_) => {
                let th = table_hash_opt.unwrap_or(0);
                cont_geom = DiffGeom::TableOrOle(th);
                format!("T:{},{},{},{}:{:016x}", q(bb.0), q(bb.1), q(bb.2), q(bb.3), th)
            }
            other if cad_kernel::is_insert(other) => {
                if let Some(ins) = cad_kernel::as_insert(other) {
                    let (ox, oy, mir, eff_rot) = insert_ocs_wcs_placement(ins);
                    let (rx, ry) = apply_r(ox, oy);
                    let blk_h = blk_hashes
                        .hashes
                        .get(&BlockDigests::key(&ins.block_name, &ly))
                        .map(|c| c.digest)
                        .unwrap_or(0);
                    let (_att_s, att_h) =
                        hash_insert_attributes(doc, &decode_ctx, ins, &ly, &layer_states, q_att);
                    let eff_block = blk_hashes.effective_block(doc, ins);
                    let eff_name = decode_ctx.decode_text(&eff_block, "");
                    let rot_deg = (eff_rot + align_rot).to_degrees().rem_euclid(360.0);
                    cont_geom = DiffGeom::Block {
                        eff_name: eff_name.clone(),
                        rows: ins.row_count.max(1),
                        cols: ins.column_count.max(1),
                        row_sp: ins.row_spacing * align_scale,
                        col_sp: ins.column_spacing * align_scale,
                        sx: mir * ins.x_scale() * align_scale,
                        sy: ins.y_scale() * align_scale,
                        rot_deg,
                        blk_hash: blk_h,
                        att_hash: att_h,
                    };
                    format!(
                        "I:{}:{}x{}@{},{}:{},{},{},{},{}:{:016x}:{:016x}",
                        eff_name,
                        ins.row_count.max(1),
                        ins.column_count.max(1),
                        (ins.row_spacing * align_scale * 100.0).round() as i64,
                        (ins.column_spacing * align_scale * 100.0).round() as i64,
                        q(rx),
                        q(ry),
                        (mir * ins.x_scale() * align_scale * 100.0).round() as i64,
                        (ins.y_scale() * align_scale * 100.0).round() as i64,
                        (rot_deg * 10.0).round() as i64,
                        blk_h,
                        att_h
                    )
                } else {
                    format!("B:{},{},{},{}", q(bb.0), q(bb.1), q(bb.2), q(bb.3))
                }
            }
            EntityType::MultiLeader(_) => {
                if let Some(ex) = mleader_opt {
                    let mh = hash_multileader_geometry(&ex, &q);
                    cont_geom = DiffGeom::MultiLeader {
                        content_type: ex.geom.content_type,
                        content_at: ex.geom.content_at,
                        leaders: ex.geom.leaders,
                    };
                    format!(
                        "ML:{},{},{},{}:{:016x}",
                        q(bb.0),
                        q(bb.1),
                        q(bb.2),
                        q(bb.3),
                        mh
                    )
                } else {
                    format!("ML:{},{},{},{}", q(bb.0), q(bb.1), q(bb.2), q(bb.3))
                }
            }
            EntityType::Tolerance(tol) => {
                let mut th = xxhash_rust::xxh3::Xxh3::new();
                hash_str(&mut th, &decode_ctx.strip_tolerance(&tol.text));
                let ip = apply_r(tol.insertion_point.x, tol.insertion_point.y);
                hash_i64(&mut th, q(ip.0));
                hash_i64(&mut th, q(ip.1));
                hash_i64(&mut th, (tol.direction.x * 1000.0).round() as i64);
                hash_i64(&mut th, (tol.direction.y * 1000.0).round() as i64);
                format!("TOL:{},{}:{:016x}", q(ip.0), q(ip.1), th.digest())
            }
            EntityType::Hatch(hat) => {
                let hh = hash_hatch_geometry(hat, &world_mat, &q);
                format!(
                    "H:{},{},{},{}:{:016x}",
                    q(bb.0),
                    q(bb.1),
                    q(bb.2),
                    q(bb.3),
                    hh
                )
            }
            EntityType::Ole2Frame(_) => {
                let oh = table_hash_opt.unwrap_or(0);
                cont_geom = DiffGeom::TableOrOle(oh);
                format!("OLE:{},{},{},{}:{:016x}", q(bb.0), q(bb.1), q(bb.2), q(bb.3), oh)
            }
            _ => format!("B:{},{},{},{}", q(bb.0), q(bb.1), q(bb.2), q(bb.3)),
        };
        let sig = format!("{}|{}|{}|{}", dt, ly, geom_fp, txt);
        let own = OwnProperties::of(doc, e.common());
        let hidden_frame = HiddenFrame::of(e, &ly, &world_mat, &blk_hashes);
        out.push(DiffEnt {
            presentation,
            handle: h_hex,
            etype: dt,
            layer: ly,
            bbox: bb,
            anchor_xy,
            exact_sig: sig,
            text_val: txt,
            color: e.common().color,
            linetype: own.linetype.to_ascii_lowercase(),
            lineweight: own.lineweight,
            thickness: crate::geometry_core::extrusion_thickness(e) * align_scale,
            elevation: diff_elevation(e) * align_scale,
            geom: cont_geom,
            hidden_frame,
        });
    }
    Ok((decode_ctx.decode_text(&raw_layout, ""), out, scale_ctx, unresolved))
}

fn diff_text_compat_score(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let aset: std::collections::HashSet<char> = ac.iter().copied().collect();
    let bset: std::collections::HashSet<char> = bc.iter().copied().collect();
    let inter = aset.intersection(&bset).count() as f64;
    let union = aset.union(&bset).count().max(1) as f64;
    let jaccard = inter / union;
    let same_prefix = ac.len().min(bc.len()) >= 2 && ac[..2] == bc[..2];
    if same_prefix {
        jaccard.max(0.35)
    } else {
        jaccard
    }
}

#[allow(clippy::too_many_arguments)]
pub fn diff_impl(
    path_a: &str,
    path_b: &str,
    layout_arg: &str,
    auto_rotate: bool,
    tol: f64,
    redline_pdf: Option<&str>,
    redline_jpg: Option<&str>,
) -> Result<DiffOutcome, String> {
    diff_impl_opts(
        path_a,
        path_b,
        layout_arg,
        auto_rotate,
        Some(tol),
        redline_pdf,
        redline_jpg,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn diff_impl_with_opts(
    path_a: &str,
    path_b: &str,
    layout_arg: &str,
    auto_rotate: bool,
    tol: f64,
    redline_pdf: Option<&str>,
    redline_jpg: Option<&str>,
    auto_align: bool,
) -> Result<DiffOutcome, String> {
    diff_impl_opts(
        path_a,
        path_b,
        layout_arg,
        auto_rotate,
        Some(tol),
        redline_pdf,
        redline_jpg,
        auto_align,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn diff_impl_opts(
    path_a: &str,
    path_b: &str,
    layout_arg: &str,
    auto_rotate: bool,
    tol_opt: Option<f64>,
    redline_pdf: Option<&str>,
    redline_jpg: Option<&str>,
    auto_align: bool,
) -> Result<DiffOutcome, String> {
    diff_impl_opts_with_theme(
        path_a,
        path_b,
        layout_arg,
        auto_rotate,
        tol_opt,
        redline_pdf,
        redline_jpg,
        auto_align,
        "color",
    )
}

/// The redline is drawn on drawing B, so its writers only know B. A is an input too.
fn check_redline_outputs(
    inputs: &[&Path],
    outputs: [Option<&str>; 2],
) -> Result<(), crate::CadError> {
    for out in outputs.into_iter().flatten() {
        crate::writeback::refuse_source_overwrite(inputs, Path::new(out))?;
    }
    Ok(())
}

/// Unjournaled files use the host snapshot as the root of their first edit.
/// Only the target of a request resolves XREFs and publishes a document ID.
fn load_diff_input(
    path: &Path,
    target: bool,
) -> Result<(CadDocument, crate::ProbeInfo, crate::cache_version::FileVersion), crate::CadError> {
    if !path.exists() {
        return Err(crate::CadError::file_not_found(path.display().to_string()));
    }
    let version = crate::cache_version::FileVersion::read(path, None)?;
    let (doc, probe) = crate::doc_loader::load_cad_doc_typed(path)?;
    let key = path.to_string_lossy();
    if target && crate::doc_loader::request_identity_pending(&key) {
        if !version.unchanged(path) {
            return Err(crate::CadError::input_changed("drawing changed during request"));
        }
        let host = crate::scene_ir::scene_host_path(path);
        let policy = crate::fidelity_ext::current_xref_sandbox_policy(&host);
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        drop(crate::fidelity_ext::resolve_xrefs_tracked(
            &doc,
            &host,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
            &policy,
            Some(&mut deps),
            None,
        ));
        crate::doc_loader::derive_request_identity(&key, version, &deps, &policy, &host)?;
    }
    Ok((doc, probe, version))
}

#[allow(clippy::too_many_arguments)]
pub fn diff_impl_opts_with_theme(
    path_a: &str,
    path_b: &str,
    layout_arg: &str,
    auto_rotate: bool,
    tol_opt: Option<f64>,
    redline_pdf: Option<&str>,
    redline_jpg: Option<&str>,
    auto_align: bool,
    theme: &str,
) -> Result<DiffOutcome, String> {
    let tol_opt = crate::error_classify::validate_finite_nonneg("--tol", tol_opt)?;
    crate::error_classify::validate_theme(theme)?;
    let (pa_path, pb_path) = (Path::new(path_a), Path::new(path_b));
    check_redline_outputs(&[pa_path, pb_path], [redline_pdf, redline_jpg])?;
    let (doc_a, probe_a, version_a) = load_diff_input(pa_path, false)?;
    let doc_a_bytes = crate::doc_loader::estimate_doc_bytes_for_doc(probe_a.file_size_bytes, &doc_a);
    let _diff_doc_a_guard = crate::memory_budget::reserve("diff primary drawing", doc_a_bytes)?;
    let (doc_b, probe_b, source_b) = load_diff_input(pb_path, true)?;
    let doc_b_bytes = crate::doc_loader::estimate_doc_bytes_for_doc(probe_b.file_size_bytes, &doc_b);
    let _diff_workspace_guard = crate::memory_budget::reserve(
        "diff dual-doc workspace",
        doc_b_bytes.saturating_add(
            doc_a
                .entities()
                .count()
                .saturating_add(doc_b.entities().count())
                .saturating_mul(256),
        ),
    )?;
    let mut diff_degraded_reasons: Vec<String> = Vec::new();
    let lineage = crate::drawing::lineage::compare(
        (&doc_a, pa_path, version_a), (&doc_b, pb_path, source_b),
    )?;
    let xref_a = crate::fidelity_ext::collect_xref_status_rs(&doc_a, pa_path);
    let xref_b = crate::fidelity_ext::collect_xref_status_rs(&doc_b, pb_path);
    crate::append_doc_degraded_reasons(&mut diff_degraded_reasons, &probe_a, &xref_a);
    crate::append_doc_degraded_reasons(&mut diff_degraded_reasons, &probe_b, &xref_b);
    let measure_b =
        crate::resolve_measure_layout_with_reason(&doc_b, layout_arg, &build_layer_states(&doc_b))?;
    let measure_a =
        crate::resolve_measure_layout_with_reason(&doc_a, layout_arg, &build_layer_states(&doc_a))?;
    let layouts = pick_diff_layouts(&doc_a, &doc_b, measure_a, measure_b);
    // Lightweight scale probe on doc_b (avoids extracting & hashing doc_b twice!)
    let scale_b_probe = probe_diff_scale_ctx(&doc_b, &layouts.b)?;
    let q_bin = (scale_b_probe.sheet_diag * 1e-6).max(scale_b_probe.coincident_tol());
    let q_step = {
        let inv = 1.0 / q_bin;
        if inv.is_finite() && inv > 0.0 {
            inv
        } else {
            1.0
        }
    };
    let (layout_name, mut ents_a, _scale_a, mut unresolved_a) =
        extract_diff_entities_aligned(&doc_a, Some(pa_path), &layouts.a, auto_rotate, None, q_step)?;
    let (_layout_b, ents_b, scale_b, unresolved_b) =
        extract_diff_entities_aligned(&doc_b, Some(pb_path), &layouts.b, auto_rotate, None, q_step)?;
    let tol = tol_opt
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| scale_b.default_diff_tol());

    let base_unchanged_tol = tol_opt
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| (1.0 / q_step).max(scale_b.geom_eps()));
    let explicit_tol = tol_opt
        .filter(|t| t.is_finite() && *t > 0.0)
        .map(|t| t * (1.0 - 1e-9));
    let mut eff_unchanged_tol = explicit_tol.unwrap_or(base_unchanged_tol);
    let alignment = if auto_align {
        let (sim_opt, mut info) =
            estimate_diff_alignment_ransac(&ents_a, &ents_b, tol, base_unchanged_tol);
        if let Some(sim) = sim_opt {
            let (_la, aligned_a, _, unresolved) = extract_diff_entities_aligned(
                &doc_a,
                Some(pa_path),
                &layouts.a,
                auto_rotate,
                Some(sim),
                q_step,
            )?;
            let residual_tol = info.rms_error * 2.5;
            let candidate_tol = explicit_tol.unwrap_or_else(|| {
                residual_tol.max(tol * 0.15).min(tol.max(scale_b.collinear_tol()))
            });
            // Compare at equal precision, allowing measured fit noise up to the
            // final match tolerance. The post-fit tolerance floor alone can
            // conceal a real small translation when scoring the identity.
            let evidence_tol = explicit_tol.unwrap_or_else(|| {
                base_unchanged_tol.max(residual_tol.min(candidate_tol))
            });
            if improves_alignment(&ents_a, &aligned_a, &ents_b, evidence_tol, &mut info)? {
                eff_unchanged_tol = candidate_tol;
                ents_a = aligned_a;
                unresolved_a = unresolved;
            }
        }
        Some(info)
    } else {
        None
    };
    let total_a = ents_a.len();
    let total_b = ents_b.len();

    // Signatures only narrow candidates. Verify geometry below quantization resolution.
    let (mut matched_a, mut matched_b, pairs, coincident) =
        match_exact_diff_entities(&ents_a, &ents_b, eff_unchanged_tol);
    let nearby = pairs.len() - coincident;
    crate::cad_trace!("diff.signature_pairs", "coincident" => coincident, "nearby" => nearby);
    let mut unchanged = pairs.len();
    // Pairs that show the same but are stored differently.
    let mut representation_only_changes: Vec<DiffItem> = Vec::new();
    let mut representation_only_total = 0;
    for (ai, bi) in pairs {
        let (ea, eb) = (&ents_a[ai], &ents_b[bi]);
        representation_only_total += note_frame_change(&mut representation_only_changes, ea, eb, eff_unchanged_tol);
    }
    let r2 = |v: f64| (v * 100.0).round() / 100.0;

    let mut changes: Vec<DiffItem> = Vec::new();
    let mut revclouds: Vec<(f64, f64, f64, f64, [u8; 3])> = Vec::new();
    let mut modified = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    let (cand_pairs, _cand_budget) = collect_diff_candidates(
        [&ents_a, &ents_b],
        [&matched_a, &matched_b],
        tol.max(scale_b.collinear_tol()),
        (scale_b.median_text_h * 2.5).max(scale_b.collinear_tol()),
        eff_unchanged_tol,
    )?;
    // Tolerance is judged before a pair is locked, never after: first as many pairs as possible
    // that are unchanged within tolerance, then the nearest remaining shapes. A greedy lock on
    // distance alone lets the entity order decide which of two in-tolerance partners wins (#1239).
    let [locked, frames_changed] = lock_diff_pairs_within_tol(
        [&ents_a, &ents_b],
        &cand_pairs,
        eff_unchanged_tol,
        [&mut matched_a, &mut matched_b],
        &mut representation_only_changes,
    )?;
    unchanged += locked;
    representation_only_total += frames_changed;
    // A maximum-cardinality matching over the in-tolerance pairs leaves no free one, so the
    // second pass only considers pairs outside tolerance (`!c.within`).
    for (bi, ai) in cand_pairs.iter().filter(|c| !c.within).map(DiffCandidate::pair) {
        if matched_a[ai] || matched_b[bi] {
            continue;
        }
        matched_a[ai] = true;
        matched_b[bi] = true;
        let ea = &ents_a[ai];
        let eb = &ents_b[bi];
        modified += 1;
        let detail = if ea.text_val != eb.text_val {
            format!("text: '{}' -> '{}'", ea.text_val, eb.text_val)
        } else if ea.layer != eb.layer {
            format!("layer: '{}' -> '{}'", ea.layer, eb.layer)
        } else if let Some(field) = ea.attribute_change(eb, eff_unchanged_tol) {
            format!("{field} changed")
        } else {
            "geometry shifted/resized".to_string()
        };
        revclouds.push((eb.bbox.0, eb.bbox.1, eb.bbox.2, eb.bbox.3, [210, 30, 180]));
        if changes.len() < DIFF_CHANGES_LIMIT {
            changes.push(DiffItem {
                status: "modified",
                entity_type: eb.etype.to_string(),
                layer: eb.layer.clone(),
                handle: eb.handle.clone(),
                bbox: [r2(eb.bbox.0), r2(eb.bbox.1), r2(eb.bbox.2), r2(eb.bbox.3)],
                detail,
                source_handle: Some(ea.handle.clone()),
            });
        }
    }

    // Tier 3: Segment-multiset topological equivalence across exploded LINEs <-> straight LWPOLYLINEs.
    // Entities on the same layer whose COMPLETE set of straight edges matches 1:1 with the opposite
    // side within `eff_unchanged_tol` are classified as `representation_only_changes` (zero real
    // geometric edits reported in `changes`).
    let mut segment_budget = DiffSegmentBudget::default();
    {
        let extract_straight_segs = |g: &DiffGeom| -> Option<Vec<([f64; 2], [f64; 2])>> {
            match g {
                DiffGeom::Line(a, b) => {
                    if (a[0] - b[0]).hypot(a[1] - b[1])
                        > cad_kernel::ScaleContext::segment_zero_eps(*a, *b)
                    {
                        Some(vec![(*a, *b)])
                    } else {
                        None
                    }
                }
                DiffGeom::Polyline {
                    pts,
                    bulges,
                    widths,
                    closed,
                } => {
                    if pts.len() < 2
                        || widths.iter().flatten().any(|w| w.abs() > eff_unchanged_tol)
                    {
                        return None;
                    }
                    let n = pts.len();
                    // An edge is straight only when its arc sagitta `0.5 * chord * |bulge|`
                    // is within `eff_unchanged_tol` (the same scale-adaptive criterion as
                    // Tier 2), never by a fixed dimensionless bulge cutoff (#1143). Every drawn
                    // edge is checked, a closed polyline's closing edge included; the trailing
                    // bulge of an open polyline belongs to no edge.
                    let drawn_edges = if *closed { n } else { n - 1 };
                    if !(0..drawn_edges).all(|i| {
                        bulge_sagitta_within_tol(
                            pts[i],
                            pts[(i + 1) % n],
                            bulges.get(i).copied().unwrap_or(0.0),
                            eff_unchanged_tol,
                        )
                    }) {
                        return None;
                    }
                    let mut segs = Vec::with_capacity(pts.len());
                    let edge_cnt = if *closed && n >= 3 { n } else { n - 1 };
                    for i in 0..edge_cnt {
                        let p0 = pts[i];
                        let p1 = pts[(i + 1) % n];
                        if (p0[0] - p1[0]).hypot(p0[1] - p1[1])
                            > cad_kernel::ScaleContext::segment_zero_eps(p0, p1)
                        {
                            segs.push((p0, p1));
                        }
                    }
                    (!segs.is_empty()).then_some(segs)
                }
                _ => None,
            }
        };

        // Single-pass O(N) layer bucketing for unmatched straight entities (replaces O(L * N) rescans).
        let mut a_by_layer: HashMap<&str, Vec<usize>> = HashMap::new();
        for (ai, ea) in ents_a.iter().enumerate() {
            if !matched_a[ai] && matches!(ea.geom, DiffGeom::Line(..) | DiffGeom::Polyline { .. }) {
                a_by_layer.entry(ea.layer.as_str()).or_default().push(ai);
            }
        }
        let mut b_by_layer: HashMap<&str, Vec<usize>> = HashMap::new();
        for (bi, eb) in ents_b.iter().enumerate() {
            if !matched_b[bi] && matches!(eb.geom, DiffGeom::Line(..) | DiffGeom::Polyline { .. }) {
                if a_by_layer.contains_key(eb.layer.as_str()) {
                    b_by_layer.entry(eb.layer.as_str()).or_default().push(bi);
                }
            }
        }
        let mut sorted_layers: Vec<&str> = a_by_layer.keys().copied().collect();
        sorted_layers.sort_unstable();
        for ly in sorted_layers {
            let Some(a_ids) = a_by_layer.get(ly) else {
                continue;
            };
            let Some(b_ids) = b_by_layer.get(ly) else {
                continue;
            };
            let mut a_segs: Vec<(usize, [f64; 2], [f64; 2])> = Vec::new();
            let mut a_ent_total: HashMap<usize, usize> = HashMap::new();
            for &ai in a_ids {
                if let Some(segs) = extract_straight_segs(&ents_a[ai].geom) {
                    a_ent_total.insert(ai, segs.len());
                    for (p0, p1) in segs {
                        a_segs.push((ai, p0, p1));
                    }
                }
            }
            if a_segs.is_empty() {
                continue;
            }
            let mut b_segs: Vec<(usize, [f64; 2], [f64; 2])> = Vec::new();
            let mut b_ent_total: HashMap<usize, usize> = HashMap::new();
            for &bi in b_ids {
                if let Some(segs) = extract_straight_segs(&ents_b[bi].geom) {
                    b_ent_total.insert(bi, segs.len());
                    for (p0, p1) in segs {
                        b_segs.push((bi, p0, p1));
                    }
                }
            }
            if b_segs.is_empty() || !segment_budget.allows_layer(a_segs.len(), b_segs.len()) {
                continue;
            }

            // Spatial RTree over B segments for O(n log n) segment pairing
            let b_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = b_segs
                .iter()
                .enumerate()
                .map(|(si, &(_, q0, q1))| {
                    GeomWithData::new(
                        Rectangle::from_corners(
                            [q0[0].min(q1[0]), q0[1].min(q1[1])],
                            [q0[0].max(q1[0]), q0[1].max(q1[1])],
                        ),
                        si,
                    )
                })
                .collect();
            let b_tree = RTree::bulk_load(b_items);
            let tol_seg = eff_unchanged_tol.max(scale_b.geom_eps());

            // Pair segments with the same distinct matching as `exploded_support`, one A entity
            // at a time: an earlier segment gives up a line a later one needs when it has
            // another, and an A entity that cannot be covered whole keeps no B segment. A
            // first-fit scan depended on R-tree order and could reject the very outline the
            // auto-align evidence accepted (#1665).
            let (seg_a, seg_b, side_a, side_b) = (&a_segs[..], &b_segs[..], &ents_a[..], &ents_b[..]);
            let candidates = |si: usize| {
                let (ai, p0, p1) = seg_a[si];
                let env = AABB::from_corners(
                    [p0[0].min(p1[0]) - tol_seg, p0[1].min(p1[1]) - tol_seg],
                    [p0[0].max(p1[0]) + tol_seg, p0[1].max(p1[1]) + tol_seg],
                );
                b_tree.locate_in_envelope_intersecting(env).filter_map(move |it| {
                    let sbi = it.data;
                    let (bi, q0, q1) = seg_b[sbi];
                    (side_a[ai].attribute_change(&side_b[bi], eff_unchanged_tol).is_none()
                        && same_segment(p0, p1, q0, q1, tol_seg))
                    .then_some(sbi)
                })
            };
            let mut matching = outline::DistinctMatching::new(seg_a.len());
            let mut start = 0;
            while start < seg_a.len() {
                let ai = seg_a[start].0;
                let end = seg_a[start..]
                    .iter()
                    .position(|&(other, ..)| other != ai)
                    .map_or(seg_a.len(), |len| start + len);
                matching.cover_group(start..end, &candidates);
                start = end;
            }
            // (ai, bi), in A segment order as before.
            let mut pairs: Vec<(usize, usize)> = (0..seg_a.len())
                .filter_map(|si| matching.mate(si).map(|sbi| (seg_a[si].0, seg_b[sbi].0)))
                .collect();
            if pairs.is_empty() {
                continue;
            }
            // Fixed-point pruning: keep ONLY entities whose 100% of segments matched
            // exclusively against opposite-side entities that are ALSO 100% matched.
            loop {
                let mut a_cnt: HashMap<usize, usize> = HashMap::new();
                let mut b_cnt: HashMap<usize, usize> = HashMap::new();
                for &(ai, bi) in &pairs {
                    *a_cnt.entry(ai).or_insert(0) += 1;
                    *b_cnt.entry(bi).or_insert(0) += 1;
                }
                let prev_len = pairs.len();
                pairs.retain(|&(ai, bi)| {
                    a_cnt.get(&ai) == a_ent_total.get(&ai) && b_cnt.get(&bi) == b_ent_total.get(&bi)
                });
                if pairs.len() == prev_len {
                    break;
                }
            }
            if !pairs.is_empty() {
                let mut rep_a: HashSet<usize> = HashSet::new();
                let mut rep_b: HashSet<usize> = HashSet::new();
                for (ai, bi) in pairs {
                    rep_a.insert(ai);
                    rep_b.insert(bi);
                }
                for ai in &rep_a {
                    matched_a[*ai] = true;
                }
                representation_only_total += rep_b.len();
                let mut sorted_rep_b: Vec<usize> = rep_b.iter().copied().collect();
                sorted_rep_b.sort_unstable();
                for bi in sorted_rep_b {
                    matched_b[bi] = true;
                    let eb = &ents_b[bi];
                    if representation_only_changes.len() < DIFF_CHANGES_LIMIT {
                        representation_only_changes.push(DiffItem {
                            status: "representation_only",
                            entity_type: eb.etype.to_string(),
                            layer: eb.layer.clone(),
                            handle: eb.handle.clone(),
                            bbox: [r2(eb.bbox.0), r2(eb.bbox.1), r2(eb.bbox.2), r2(eb.bbox.3)],
                            detail: "topologically equivalent segment multiset (explode/join)".to_string(),
                            source_handle: None,
                        });
                    }
                }
                unchanged += rep_a.len().min(rep_b.len());
            }
        }
    }

    for (bi, eb) in ents_b.iter().enumerate() {
        if matched_b[bi] {
            continue;
        }
        added += 1;
        revclouds.push((eb.bbox.0, eb.bbox.1, eb.bbox.2, eb.bbox.3, [20, 165, 65]));
        if changes.len() < DIFF_CHANGES_LIMIT {
            changes.push(DiffItem {
                status: "added",
                entity_type: eb.etype.to_string(),
                layer: eb.layer.clone(),
                handle: eb.handle.clone(),
                bbox: [r2(eb.bbox.0), r2(eb.bbox.1), r2(eb.bbox.2), r2(eb.bbox.3)],
                detail: if eb.text_val.is_empty() {
                    "new entity".to_string()
                } else {
                    format!("added text '{}'", eb.text_val)
                },
                source_handle: None,
            });
        }
    }

    for (ai, ea) in ents_a.iter().enumerate() {
        if !matched_a[ai] {
            removed += 1;
            revclouds.push((ea.bbox.0, ea.bbox.1, ea.bbox.2, ea.bbox.3, [215, 35, 35]));
            if changes.len() < DIFF_CHANGES_LIMIT {
                changes.push(DiffItem {
                    status: "removed",
                    entity_type: ea.etype.to_string(),
                    layer: ea.layer.clone(),
                    handle: ea.handle.clone(),
                    bbox: [r2(ea.bbox.0), r2(ea.bbox.1), r2(ea.bbox.2), r2(ea.bbox.3)],
                    detail: if ea.text_val.is_empty() {
                        "removed entity".to_string()
                    } else {
                        format!("removed text '{}'", ea.text_val)
                    },
                    source_handle: Some(ea.handle.clone()),
                });
            }
        }
    }

    // Cap revclouds to avoid cluttering huge diffs
    let total_changes = added + removed + modified;
    let changes_truncated = total_changes > changes.len();
    let revclouds_truncated = revclouds.len() > 400;
    revclouds.truncate(400);

    let mut out_pdf = None;
    if let Some(pdf_p) = redline_pdf {
        export_diff_redline_pdf(
            path_b,
            pdf_p,
            &layouts.b,
            auto_rotate,
            theme,
            &revclouds,
            None,
        )?;
        out_pdf = Some(pdf_p.to_string());
    }

    let mut out_jpg = None;
    if let Some(jpg_p) = redline_jpg {
        render_file_with_revclouds(
            path_b,
            jpg_p,
            &layouts.b,
            auto_rotate,
            theme,
            None,
            1200,
            180,
            None,
            None,
            false,
            &revclouds,
        )?;
        out_jpg = Some(jpg_p.to_string());
    }

    let mut degradation = cad_kernel::DegradationMeta::from_reasons(diff_degraded_reasons);
    segment_budget.report(&mut degradation);
    if unresolved_a + unresolved_b > 0 {
        degradation.push("curve_geometry_unresolved");
    }
    crate::cad_flow_step!(
        "diff.run",
        format!(
            "{}vs{}",
            crate::cad_trace::compact_path(path_a),
            crate::cad_trace::compact_path(path_b)
        ),
        format!("changes={total_changes},add={added},rem={removed},mod={modified}")
    );
    Ok(DiffOutcome {
        document_changes: (doc_a.header.insertion_units != doc_b.header.insertion_units)
            .then_some(DocumentChanges {
                insunits: UnitChange {
                    from: doc_a.header.insertion_units,
                    to: doc_b.header.insertion_units,
                },
            }),
        ok: true,
        file_a: path_a.to_string(),
        file_b: path_b.to_string(),
        layout: layout_name,
        layout_selection_reason: layouts.reason,
        active_layout_per_tilemode: layouts.active_layout_per_tilemode,
        target_layout: layouts.b,
        total_a: total_a + unresolved_a,
        total_b: total_b + unresolved_b,
        unresolved_a,
        unresolved_b,
        unchanged,
        added,
        removed,
        modified,
        changes,
        redline_pdf: out_pdf,
        redline_jpg: out_jpg,
        changes_truncated,
        revclouds_truncated,
        total_changes,
        representation_only_total,
        representation_only_truncated: representation_only_total > representation_only_changes.len(),
        representation_only_changes,
        lineage,
        alignment,
        degradation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    mod auto_align_turn;
    mod redundant_vertices;

    #[test]
    fn att_offset_quantizer_maps_offsets_like_apply_r_without_translation() {
        let q_step = 1000.0;
        let rad = (-30f64).to_radians();
        let (cos_a, sin_a) = (rad.cos(), rad.sin());
        // Turns 90° and doubles, with a translation that must never reach an offset.
        let sim = Similarity2D::from_ab_t(0.0, 2.0, 8500.0, -1234.5).unwrap();
        // The point map `extract_diff_entities_aligned` builds as `apply_r`: UCS, then alignment.
        let apply_r = |x: f64, y: f64| {
            let (rx, ry) = rot_xy(x, y, cos_a, sin_a);
            sim.apply_pt(rx, ry)
        };
        let q_att = att_offset_quantizer(Some((cos_a, sin_a)), Some(sim), q_step);
        let (dx, dy) = (10.0, 20.0);
        for (ox, oy) in [(100.0, 100.0), (12_345_678.9, -987_654.3)] {
            let (px, py) = (ox + dx, oy + dy);
            let (ax, ay) = sim.apply_pt(px, py);
            let (bx, by) = sim.apply_pt(ox, oy);
            let (vx, vy) = sim.apply_vec(dx, dy);
            let near = (ax - bx - vx).abs() < 1e-6 && (ay - by - vy).abs() < 1e-6;
            assert!(near, "apply_pt(p) - apply_pt(o) != apply_vec(p - o) at {ox},{oy}");
            let (fp, fo) = (apply_r(px, py), apply_r(ox, oy));
            assert_eq!(
                q_att(dx, dy),
                (quantize(fp.0 - fo.0, q_step), quantize(fp.1 - fo.1, q_step)),
                "offset from {ox},{oy}"
            );
        }
        assert_eq!(q_att(dx, dy), (-24_641, 37_321));
        // The translation stays out: mapping the offset as a point would move it by (tx, ty).
        let (tx, ty) = apply_r(dx, dy);
        assert_ne!(q_att(dx, dy), (quantize(tx, q_step), quantize(ty, q_step)));
        // Without UCS or alignment the offset is only quantised.
        assert_eq!(att_offset_quantizer(None, None, q_step)(dx, dy), (10_000, 20_000));
    }

    #[test]
    fn canonical_order_matches_exhaustive_rotations() {
        for n in 0..=8 {
            for mut code in 0..3usize.pow(n as u32) {
                let points: Vec<_> = (0..n).map(|_| {
                    let digit = code % 3;
                    code /= 3;
                    digit
                }).collect();
                let mut reversed = points.clone();
                reversed.reverse();
                for closed in [false, true] {
                    let mut expected = points.clone();
                    for mut candidate in [points.clone(), reversed.clone()] {
                        for _ in 0..if closed { n } else { 1 } {
                            expected = expected.min(candidate.clone());
                            if closed {
                                candidate.rotate_left(1);
                            }
                        }
                    }
                    let actual = canonical_traversal(n, closed, |i| points[i], |i| reversed[i]);
                    assert_eq!(actual.collect::<Vec<_>>(), expected, "{points:?} closed={closed}");
                }
            }
        }
        let hash = hash_polyline_canonical_dn;
        let path = [(1, 2, 3), (4, 5, -6), (7, 8, 9)];
        assert_eq!(hash(&path, false), hash(&[(7, 8, 6), (4, 5, -3), (1, 2, 0)], false));
        assert_eq!(hash(&path, true), hash(&[(7, 8, 6), (4, 5, -3), (1, 2, -9), (7, 8, 0)], true));
    }
    use acadrust::entities::{
        Arc, Circle, Dimension, DimensionAligned, Ellipse, Insert, Leader, Line, LwPolyline,
        LwVertex, Polyline2D, Spline, Table, Text, Vertex2D,
    };
    use acadrust::tables::BlockRecord;
    use acadrust::{DxfWriter, Vector2, Vector3};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TOPO_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dxf_path(tag: &str) -> PathBuf {
        let seq = TOPO_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "cadpeek_topology_{}_{}_{}.dxf",
            std::process::id(),
            seq,
            tag
        ))
    }

    struct TempGuard(Vec<PathBuf>);
    impl Drop for TempGuard {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = fs::remove_file(p);
            }
        }
    }

    #[test]
    fn test_frames_meter_units_and_metadata() {
        let p = temp_dxf_path("meter_frames");
        let _guard = TempGuard(vec![p.clone()]);

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 6; // meters
        let mut frame = LwPolyline::new();
        frame.close();
        for (x, y) in [(0.0, 0.0), (0.841, 0.0), (0.841, 0.594), (0.0, 0.594)] {
            frame.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(frame)).unwrap();
        let txt = Text::with_value("SITE PLAN".to_string(), Vector3::new(0.6, 0.08, 0.0))
            .with_height(0.02);
        doc.add_entity(EntityType::Text(Box::new(txt))).unwrap();
        DxfWriter::new(&doc).write_to_file(&p).unwrap();

        let res = frames_impl(p.to_str().unwrap(), "auto", false, None, None, "color", 800, 100)
            .unwrap();
        assert_eq!(res.frame_count, 1);
        assert_eq!(res.total_frames_detected, 1);
        assert!(!res.frames_truncated);
        assert_eq!(res.frames[0].title, "Frame_1");
    }

    #[test]
    fn test_audit_insunits_bulge_standard_dim_and_spatial_area_checks() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 6; // meters

        // Closed LwPolyline 10x10m square at [0..10] x [0..10] -> 100 m2
        let mut sq = LwPolyline::new();
        sq.close();
        for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
            sq.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(sq)).unwrap();

        // Semicircle bulge LwPolyline (diameter 4 along x=[20..24], bulge=1.0 & 1.0 -> r=2 circle)
        let mut bulged = LwPolyline::new();
        bulged.close();
        bulged.vertices.push(LwVertex::with_bulge(Vector2::new(20.0, 0.0), 1.0));
        bulged.vertices.push(LwVertex::with_bulge(Vector2::new(24.0, 0.0), 1.0));
        doc.add_entity(EntityType::LwPolyline(bulged)).unwrap();

        // Polyline2D 2x3 rectangle at [30..32] x [0..3] -> 6 m2
        let mut p2 = Polyline2D::new();
        p2.flags.set_closed(true);
        for (x, y) in [(30.0, 0.0), (32.0, 0.0), (32.0, 3.0), (30.0, 3.0)] {
            p2.vertices.push(Vertex2D::new(Vector3::new(x, y, 0.0)));
        }
        doc.add_entity(EntityType::Polyline2D(Box::new(p2))).unwrap();

        // Full Ellipse at (40, 2) with major=(2,0), ratio=0.5 -> area = pi*2*1 ~ 6.28
        let el = Ellipse::from_center_axes(Vector3::new(40.0, 2.0, 0.0), Vector3::new(2.0, 0.0, 0.0), 0.5);
        doc.add_entity(EntityType::Ellipse(Box::new(el))).unwrap();

        // Closed Spline
        let sp = Spline::from_control_points(
            2,
            vec![
                Vector3::new(50.0, 0.0, 0.0),
                Vector3::new(52.0, 0.0, 0.0),
                Vector3::new(52.0, 2.0, 0.0),
                Vector3::new(50.0, 2.0, 0.0),
            ],
        );
        doc.add_entity(EntityType::Spline(Box::new(sp))).unwrap();

        // Area text inside square -> matches 100 m2
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("S=100.0 m2".to_string(), Vector3::new(5.0, 5.0, 0.0))
                .with_height(0.5)),
        ))
        .unwrap();
        // Distant area text at (500, 500) -> must NOT blindly match the 100 m2 square!
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("S=100.0 m2".to_string(), Vector3::new(500.0, 500.0, 0.0))
                .with_height(0.5)),
        ))
        .unwrap();

        // Standard annotations ("EQ.", "TYP.", "均分") & associative "L=<>mm" must NOT be flagged
        for txt in ["EQ.", "TYP.", "均分", "L=<>mm"] {
            let mut dim = DimensionAligned::new(
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(10.0, 0.0, 0.0),
            );
            dim.base.text = txt.to_string();
            doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
                .unwrap();
        }

        let out = audit_doc(&doc, "auto", false).unwrap();
        assert_eq!(out.insunits, 6);
        assert_eq!(out.insunits_name, "meters");
        assert!(out.dim_anomalies.is_empty(), "got anomalies: {}", out.dim_anomalies.len());
        assert_eq!(out.top_loops[0].area_m2, Some(100.0));
        assert!(out.top_loops.iter().any(|l| l.source == "polyline2d"));
        assert!(out.top_loops.iter().any(|l| l.source == "ellipse"));
        assert_eq!(out.area_checks.len(), 2);
        assert_eq!(out.area_checks[0].status, "match");
        assert_eq!(out.area_checks[1].status, "no_loop");
    }

    #[test]
    fn test_audit_suppresses_descriptive_and_schematic_dim_false_positives() {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("8#施工支洞开挖支护程序示意图".to_string(), Vector3::new(0.0, 20.0, 0.0))
                .with_height(3.0)),
        ))
        .unwrap();

        for (i, label) in [
            "支护滞后掌子面10～15m进行",
            "开挖循环进尺3.0～4.0m",
        ]
        .iter()
        .enumerate()
        {
            let mut dim = DimensionAligned::new(
                Vector3::new(0.0, (i as f64) * 10.0, 0.0),
                Vector3::new(40.7, (i as f64) * 10.0, 0.0),
            );
            dim.base.text = (*label).to_string();
            doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
                .unwrap();
        }

        let out = audit_doc(&doc, "auto", false).unwrap();
        assert_eq!(out.drawing_regime, "schematic_or_diagram");
        assert!(
            out.dim_anomalies.is_empty(),
            "descriptive/schematic dim notes must not produce high tamper anomalies: {:?}",
            out.dim_anomalies.iter().map(|a| &a.shown).collect::<Vec<_>>()
        );
        assert_eq!(out.schematic_dim_notes_count, 2);
    }

    #[test]
    fn test_audit_expanded_insert_rtree_leader_binding() {
        let mut doc = CadDocument::new();
        let mut blk = BlockRecord::new("BIG_BLK");
        let blk_h = doc.allocate_handle();
        blk.handle = blk_h;
        blk.block_entity_handle = doc.allocate_handle();
        blk.block_end_handle = doc.allocate_handle();
        blk.base_point = Vector3::new(10.0, 10.0, 0.0);
        doc.block_records.add(blk).unwrap();

        // Add >= 8 entities inside block so top-level INSERT expands
        // Local x=[10..20], y=[10..17]; with base_point=(10,10) and insert=(100,200), world is [100..110] x [200..207]
        for i in 0..8 {
            let mut ln = Line::from_coords(10.0, 10.0 + (i as f64), 0.0, 20.0, 10.0 + (i as f64), 0.0);
            ln.common.owner_handle = blk_h;
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        let ins = Insert::new("BIG_BLK", Vector3::new(100.0, 200.0, 0.0));
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

        let mut ld = Leader::new();
        ld.vertices = vec![Vector3::new(105.0, 203.0, 0.0), Vector3::new(115.0, 215.0, 0.0)];
        doc.add_entity(EntityType::Leader(Box::new(ld))).unwrap();

        let out = audit_doc(&doc, "auto", false).unwrap();
        assert_eq!(out.leader_bindings.len(), 1);
        let dist = out.leader_bindings[0].target_distance.unwrap();
        assert!(dist < 1.0, "leader bound to world-transformed block child must have dist < 1.0, got {dist}");
    }

    #[test]
    fn test_audit_gap_tol_open_cycle_stitching() {
        let mut doc = CadDocument::new();
        // 0.2-gap rectangle -> 20 x 10 = 200 loop when gap_tol >= 0.2, open when gap_tol = 0.1
        for (x0, y0, x1, y1) in [
            (60.0, 0.0, 80.0, 0.0),
            (80.0, 0.2, 80.0, 10.0),
            (80.0, 10.0, 60.0, 10.0),
            (60.0, 10.0, 60.0, 0.0),
            // 5.0-gap U-shape -> must stay open even with gap_tol = 0.5
            (100.0, 0.0, 120.0, 0.0),
            (120.0, 0.0, 120.0, 10.0),
            (120.0, 10.0, 105.0, 10.0),
        ] {
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
        }
        let out_half = audit_doc_ex(&doc, "auto", false, 0.5).unwrap();
        assert_eq!(out_half.stitched_open_cycles, 1);
        assert!((out_half.top_loops[0].area_cad - 200.0).abs() < 5.0);

        let out_tight = audit_doc_ex(&doc, "auto", false, 0.1).unwrap();
        assert_eq!(out_tight.stitched_open_cycles, 0);
    }

    #[test]
    fn diff_preserves_projected_shape_and_homogeneous_weights() {
        let circle = crate::transform::ProjectedArc {
            center: (12.0, 25.0), u: (20., 0.), v: (0., 20.), start: 0., sweep: TAU,
        };
        let mut other = crate::transform::ProjectedArc {
            u: (0., -20.), v: (-20., 0.), ..circle
        };
        assert!(conic_within_tol(&circle, &other, 1e-6));
        other.u.1 = -19.999;
        assert!(!conic_within_tol(&circle, &other, 1e-6));
        let mut spline = Spline::from_control_points(2, vec![
            Vector3::new(0., 0., 0.), Vector3::new(10., 0.0001, 0.), Vector3::new(20., 0., 0.),
        ]);
        let controls = |sp: &Spline| crate::curves::spline_controls(sp, |p| p).unwrap();
        let a = controls(&spline);
        spline.weights = vec![2., 2., 2.];
        spline.control_points.reverse();
        assert!(spline_within_tol(&a, &controls(&spline), 1e-8));
        spline.weights[1] = 0.5;
        assert!(!spline_within_tol(&a, &controls(&spline), 1e-8));
    }

    #[test]
    fn test_diff_detects_70th_vertex_block_edit_table_edit_and_mirrored_arc() {
        let pa = temp_dxf_path("diff_a");
        let pb = temp_dxf_path("diff_b");
        let _guard = TempGuard(vec![pa.clone(), pb.clone()]);

        let build_doc = |v70_y: f64, blk_line_x2: f64, cell_txt: &str, mirror_arc: bool| {
            let mut doc = CadDocument::new();
            // 1. 75-vertex LwPolyline (edit at vertex 70 > 64)
            let mut lp = LwPolyline::new();
            for i in 0..75 {
                let y = if i == 70 { v70_y } else { 0.0 };
                lp.add_point(Vector2::new(i as f64, y));
            }
            doc.add_entity(EntityType::LwPolyline(lp)).unwrap();

            // 2. INSERT referencing BLK_EDIT
            let mut blk = BlockRecord::new("BLK_EDIT");
            let blk_h = doc.allocate_handle();
            blk.handle = blk_h;
            blk.block_entity_handle = doc.allocate_handle();
            blk.block_end_handle = doc.allocate_handle();
            doc.block_records.add(blk).unwrap();
            let mut bln = Line::from_coords(0.0, 0.0, 0.0, blk_line_x2, 0.0, 0.0);
            bln.common.owner_handle = blk_h;
            doc.add_entity(EntityType::Line(bln)).unwrap();
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(
                "BLK_EDIT",
                Vector3::new(1000.0, 1000.0, 0.0),
            ))))
            .unwrap();

            // 3. Table cell edit
            let mut tbl = Table::new(Vector3::new(2000.0, 2000.0, 0.0), 1, 1);
            tbl.rows[0].cells[0].set_text(cell_txt);
            doc.add_entity(EntityType::Table(Box::new(tbl))).unwrap();

            // 4. Equivalent Arc with +z vs mirrored -z normal
            let arc = if mirror_arc {
                let mut a = Arc::from_coords(0.0, 3000.0, 0.0, 10.0, std::f64::consts::FRAC_PI_2, PI);
                a.normal = Vector3::new(0.0, 0.0, -1.0);
                a
            } else {
                Arc::from_coords(0.0, 3000.0, 0.0, 10.0, 0.0, std::f64::consts::FRAC_PI_2)
            };
            doc.add_entity(EntityType::Arc(arc)).unwrap();
            doc
        };

        let doc_a = build_doc(0.0, 10.0, "OLD_CELL", false);
        let doc_b = build_doc(5.0, 25.0, "NEW_CELL", true);
        DxfWriter::new(&doc_a).write_to_file(&pa).unwrap();
        DxfWriter::new(&doc_b).write_to_file(&pb).unwrap();

        let res = diff_impl(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "auto",
            false,
            5.0,
            None,
            None,
        )
        .unwrap();
        // Arc is unchanged (1), while LwPolyline (v70), Insert (block edit), and Table (cell edit) are modified (3)!
        assert_eq!(res.unchanged, 1, "mirrored equivalent arc must be unchanged; changes={:?}", res.changes.iter().map(|c| (&c.entity_type, &c.status, &c.detail)).collect::<Vec<_>>());
        assert_eq!(res.modified, 3);
        assert_eq!(res.total_changes, 3);
        assert!(!res.changes_truncated);
    }

    #[test]
    fn test_parse_claimed_area_m2_thousands_and_decimals() {
        assert_eq!(parse_claimed_area_m2("1,200 m²"), Some(1200.0));
        assert_eq!(parse_claimed_area_m2("1,200.50 m²"), Some(1200.5));
        assert_eq!(parse_claimed_area_m2("1.200,5 m²"), Some(1200.5));
        assert_eq!(parse_claimed_area_m2("12,5 m²"), Some(12.5));
        assert_eq!(parse_claimed_area_m2("面积=12,345,678 m2"), Some(12_345_678.0));
        assert_eq!(parse_claimed_area_m2("S: 0,500 ㎡"), Some(0.5));
    }

    #[test]
    fn test_diff_auto_align_translated_rotated_scaled_zero_false_positives() {
        let pa = temp_dxf_path("align_a");
        let pb = temp_dxf_path("align_b");
        let _guard = TempGuard(vec![pa.clone(), pb.clone()]);

        // Transform A (meters) -> B (mm): rotate +90 deg, scale 1000x, translate (+50000, -12000)
        let xform = |x: f64, y: f64| -> (f64, f64) { (-y * 1000.0 + 50_000.0, x * 1000.0 - 12_000.0) };

        let mut doc_a = CadDocument::new();
        let mut doc_b = CadDocument::new();

        // 4 structural walls + 2 interior partitions (in meters for A, transformed mm for B)
        let segs = [
            (0.0, 0.0, 10.0, 0.0),
            (10.0, 0.0, 10.0, 8.0),
            (10.0, 8.0, 0.0, 8.0),
            (0.0, 8.0, 0.0, 0.0),
            (5.0, 0.0, 5.0, 8.0),
            (0.0, 4.0, 5.0, 4.0),
        ];
        for (idx, &(x0, y0, x1, y1)) in segs.iter().enumerate() {
            doc_a
                .add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
            let (bx0, by0) = xform(x0, y0);
            // Modify ONLY segment #5 (interior partition moved by 0.25m = 250mm in B)
            let (bx1, by1) = if idx == 5 {
                xform(x1, y1 + 0.25)
            } else {
                xform(x1, y1)
            };
            doc_b
                .add_entity(EntityType::Line(Line::from_coords(bx0, by0, 0.0, bx1, by1, 0.0)))
                .unwrap();
        }

        // Circle + Arc
        doc_a
            .add_entity(EntityType::Circle(Circle::from_coords(2.5, 2.0, 0.0, 0.8)))
            .unwrap();
        let (cbx, cby) = xform(2.5, 2.0);
        doc_b
            .add_entity(EntityType::Circle(Circle::from_coords(cbx, cby, 0.0, 800.0)))
            .unwrap();

        doc_a
            .add_entity(EntityType::Arc(Arc::from_coords(
                7.5,
                2.0,
                0.0,
                1.0,
                0.0,
                std::f64::consts::FRAC_PI_2,
            )))
            .unwrap();
        let (abx, aby) = xform(7.5, 2.0);
        doc_b
            .add_entity(EntityType::Arc(Arc::from_coords(
                abx,
                aby,
                0.0,
                1000.0,
                std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI,
            )))
            .unwrap();

        // 5 unique landmark texts (4 exact + 1 outlier edited/moved to verify RANSAC robustness)
        for (txt, x, y) in [
            ("AXIS-A1", 0.0, -1.0),
            ("AXIS-B1", 10.0, -1.0),
            ("AXIS-A2", 0.0, 9.0),
            ("AXIS-B2", 10.0, 9.0),
        ] {
            doc_a
                .add_entity(EntityType::Text(
                    Box::new(Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(0.3)),
                ))
                .unwrap();
            let (tx, ty) = xform(x, y);
            doc_b
                .add_entity(EntityType::Text(
                    Box::new(Text::with_value(txt.to_string(), Vector3::new(tx, ty, 0.0))
                        .with_height(300.0)),
                ))
                .unwrap();
        }
        // 1 edited room label at the same landmark position
        doc_a
            .add_entity(EntityType::Text(
                Box::new(Text::with_value("ROOM-101".to_string(), Vector3::new(2.5, 6.0, 0.0))
                    .with_height(0.3)),
            ))
            .unwrap();
        let (rtx, rty) = xform(2.5, 6.0);
        doc_b
            .add_entity(EntityType::Text(
                Box::new(Text::with_value("ROOM-102".to_string(), Vector3::new(rtx, rty, 0.0))
                    .with_height(300.0)),
            ))
            .unwrap();

        DxfWriter::new(&doc_a).write_to_file(&pa).unwrap();
        DxfWriter::new(&doc_b).write_to_file(&pb).unwrap();

        // Without --auto-align: complete mismatch (0 unchanged)
        let raw = diff_impl_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(raw.unchanged, 0);
        assert!(raw.alignment.is_none());

        // With --auto-align (default scale-adaptive tol): recovers scale=1000, rot=90°, 0 false positives, detects ONLY the 2 real edits!
        let aligned = diff_impl_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            true,
        )
        .unwrap();
        let info = aligned.alignment.as_ref().expect("alignment info present");
        assert!(info.applied, "info={:?}", info);
        assert_eq!(info.method, "landmarks_ransac");
        assert!((info.scale - 1000.0).abs() < 0.01, "scale={}", info.scale);
        assert!((info.rotation_deg - 90.0).abs() < 0.1, "rot={}", info.rotation_deg);
        assert!(info.rms_error < 1e-2, "rms={}", info.rms_error);
        assert_eq!(aligned.added, 0, "changes={:?}", aligned.changes.iter().map(|c| (&c.status, &c.entity_type, &c.detail)).collect::<Vec<_>>());
        assert_eq!(aligned.removed, 0, "changes={:?}", aligned.changes.iter().map(|c| (&c.status, &c.entity_type, &c.detail)).collect::<Vec<_>>());
        assert_eq!(aligned.modified, 2, "changes={:?}", aligned.changes.iter().map(|c| (&c.status, &c.entity_type, &c.detail)).collect::<Vec<_>>());
        assert_eq!(aligned.unchanged, aligned.total_a - 2);

        // Explicit `--tol 300.0` takes strict precedence over `--auto-align`'s heuristic eps (`P1-G`):
        // the 250mm partition shift is within 300.0mm, leaving only the text edit (`ROOM-101` -> `ROOM-102`).
        let aligned_explicit_tol = diff_impl_with_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            300.0,
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(aligned_explicit_tol.modified, 1);
    }

    #[test]
    fn test_diff_metric_18x12m_no_false_pair_with_default_tol() {
        let pa = temp_dxf_path("metric_a");
        let pb = temp_dxf_path("metric_b");
        let _guard = TempGuard(vec![pa.clone(), pb.clone()]);

        let build_metric = |room_x: f64| {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 6; // meters
            let mut border = LwPolyline::new();
            border.is_closed = true;
            for (x, y) in [(0.0, 0.0), (18.0, 0.0), (18.0, 12.0), (0.0, 12.0)] {
                border.add_point(Vector2::new(x, y));
            }
            doc.add_entity(EntityType::LwPolyline(border)).unwrap();
            for (txt, x, y) in [
                ("1", 2.0, -0.8),
                ("2", 8.0, -0.8),
                ("3", 14.0, -0.8),
                ("A", -0.8, 2.0),
                ("B", -0.8, 9.0),
                ("会议室 36.0㎡", room_x, 3.0),
            ] {
                doc.add_entity(EntityType::Text(
                    Box::new(Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(0.25)),
                ))
                .unwrap();
            }
            doc
        };

        DxfWriter::new(&build_metric(3.5)).write_to_file(&pa).unwrap();
        DxfWriter::new(&build_metric(6.5)).write_to_file(&pb).unwrap();

        let res = diff_impl_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(res.unchanged, 6, "all 6 unchanged entities must stay unchanged; changes={:?}", res.changes.iter().map(|c| &c.detail).collect::<Vec<_>>());
        assert_eq!(res.added, 1);
        assert_eq!(res.removed, 1);
        assert_eq!(res.modified, 0, "unrelated distant texts must never cross-pair as modified");
    }

    #[test]
    fn max_bipartite_matching_reroutes_a_greedy_lock() {
        // The greedy pass takes (0, 0) and strands b=1; one augmenting path moves b=0 to a=1.
        assert_eq!(max_bipartite_matching(2, 2, &[(0, 0), (0, 1), (1, 0)]), vec![(0, 1), (1, 0)]);
        // A greedy seed that is already maximum is returned as it is.
        assert_eq!(max_bipartite_matching(2, 2, &[(1, 1), (0, 0), (0, 1)]), vec![(0, 0), (1, 1)]);
        assert_eq!(max_bipartite_matching(2, 1, &[(0, 0), (1, 0)]), vec![(0, 0)]);
        assert!(max_bipartite_matching(3, 0, &[]).is_empty());
    }

    #[test]
    fn max_bipartite_matching_keeps_the_first_listed_pairs_at_equal_cardinality() {
        // Same graph, two edge orders: the matching follows the order, which is how a pair that
        // hides the same spline frame is preferred (#987).
        let edges = [(0, 1), (1, 0), (0, 0), (1, 1)];
        assert_eq!(max_bipartite_matching(2, 2, &edges), vec![(0, 1), (1, 0)]);
        let edges = [(1, 1), (0, 0), (0, 1), (1, 0)];
        assert_eq!(max_bipartite_matching(2, 2, &edges), vec![(0, 0), (1, 1)]);
        // A repeated edge and a B with no edge at all are harmless.
        assert_eq!(max_bipartite_matching(3, 3, &[(2, 0), (2, 0), (0, 0), (1, 0)]).len(), 1);
    }

    #[test]
    fn max_bipartite_matching_is_invariant_to_file_b_order_for_distinct_costs() {
        // A = [a0, a1], B = [b0, b1, b2] with canonical edges (b, a, cost):
        //   (b0, a0, 0.1), (b1, a0, 0.2), (b0, a1, 0.9), (b2, a0, 0.9).
        // Visiting roots in raw file-B order let [b0, b2, b1] augment b2 (0.9) into a0 before
        // b1 (0.2). First-appearance root order from sorted edges keeps {(b0, a1), (b1, a0)}
        // across every permutation of B.
        let canonical_edges = [(0usize, 0usize, 0.1_f64), (1, 0, 0.2), (0, 1, 0.9), (2, 0, 0.9)];
        let perms = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        for perm in perms {
            let mut file_pos = [0usize; 3];
            for (idx, &canon_b) in perm.iter().enumerate() {
                file_pos[canon_b] = idx;
            }
            let mut ranked: Vec<(f64, usize, usize, usize, usize)> = canonical_edges
                .iter()
                .map(|&(cb, a, cost)| (cost, cb, a, file_pos[cb], a))
                .collect();
            ranked.sort_by(|x, y| {
                x.0.total_cmp(&y.0)
                    .then_with(|| x.1.cmp(&y.1))
                    .then_with(|| x.2.cmp(&y.2))
            });
            let edges: Vec<(usize, usize)> = ranked.iter().map(|r| (r.3, r.4)).collect();
            let mut matched: Vec<(usize, usize)> = max_bipartite_matching(3, 2, &edges)
                .into_iter()
                .map(|(fb, a)| (perm[fb], a))
                .collect();
            matched.sort_unstable();
            assert_eq!(matched, vec![(0, 1), (1, 0)], "perm={perm:?} edges={edges:?}");
        }
    }

    #[test]
    fn bbox_bounds_dist_rejects_non_finite_coordinates() {
        assert_eq!(bbox_bounds_dist((0.0, 0.0, 100.0, 100.0), (0.0, 0.0, 100.5, 100.5)), Some(0.5));
        assert_eq!(bbox_bounds_dist((-10.0, -5.0, 10.0, 5.0), (-10.0, -5.0, 10.0, 5.0)), Some(0.0));
        let finite = (0.0, 0.0, 10.0, 10.0);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(bbox_bounds_dist((bad, 0.0, 10.0, 10.0), finite), None);
            assert_eq!(bbox_bounds_dist((0.0, bad, 10.0, 10.0), finite), None);
            assert_eq!(bbox_bounds_dist((0.0, 0.0, bad, 10.0), finite), None);
            assert_eq!(bbox_bounds_dist((0.0, 0.0, 10.0, bad), finite), None);
            assert_eq!(bbox_bounds_dist(finite, (bad, 0.0, 10.0, 10.0)), None);
            assert_eq!(bbox_bounds_dist(finite, (0.0, bad, 10.0, 10.0)), None);
            assert_eq!(bbox_bounds_dist(finite, (0.0, 0.0, bad, 10.0)), None);
            assert_eq!(bbox_bounds_dist(finite, (0.0, 0.0, 10.0, bad)), None);
        }
        // Finite difference overflowing to infinity must also be rejected.
        assert_eq!(
            bbox_bounds_dist((f64::MAX, 0.0, f64::MAX, 0.0), (-f64::MAX, 0.0, 0.0, 0.0)),
            None
        );
    }

    /// Exhaustive maximum for small graphs, independent of the augmenting-path code.
    fn brute_force_max_matching(n_b: usize, n_a: usize, edges: &[(usize, usize)]) -> usize {
        fn best_from(b: usize, adj: &[Vec<usize>], used: &mut [bool]) -> usize {
            if b == adj.len() {
                return 0;
            }
            let mut best = best_from(b + 1, adj, used);
            for &a in &adj[b] {
                if !used[a] {
                    used[a] = true;
                    best = best.max(1 + best_from(b + 1, adj, used));
                    used[a] = false;
                }
            }
            best
        }
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_b];
        for &(b, a) in edges {
            adj[b].push(a);
        }
        best_from(0, &adj, &mut vec![false; n_a])
    }

    #[test]
    fn max_bipartite_matching_equals_brute_force_on_random_graphs() {
        // Failed searches keep their stamps until the next augmentation; that pruning must never
        // hide an augmenting path. Compare with an exhaustive search on many small graphs.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |m: usize| -> usize {
            // Knuth's MMIX linear congruential generator: deterministic, no extra crate.
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) as usize) % m
        };
        for _ in 0..2000 {
            let n_b = next(7);
            let n_a = next(7);
            let mut edges: Vec<(usize, usize)> = Vec::new();
            if n_b > 0 && n_a > 0 {
                let tries = next(n_b * n_a + 1);
                for _ in 0..tries {
                    let edge = (next(n_b), next(n_a));
                    if !edges.contains(&edge) {
                        edges.push(edge);
                    }
                }
            }
            let pairs = max_bipartite_matching(n_b, n_a, &edges);
            let mut used_b = vec![false; n_b];
            let mut used_a = vec![false; n_a];
            for &(b, a) in &pairs {
                assert!(edges.contains(&(b, a)), "pair ({b}, {a}) is not an edge of {edges:?}");
                assert!(!std::mem::replace(&mut used_b[b], true), "b={b} paired twice in {pairs:?}");
                assert!(!std::mem::replace(&mut used_a[a], true), "a={a} paired twice in {pairs:?}");
            }
            assert_eq!(
                pairs.len(),
                brute_force_max_matching(n_b, n_a, &edges),
                "{n_b}x{n_a} edges={edges:?} pairs={pairs:?}"
            );
        }
    }

    #[test]
    fn max_bipartite_matching_follows_an_augmenting_path_as_long_as_the_drawing() {
        // The greedy seed takes every (i, i + 1), leaving b = n - 1 and a = 0 free; the only
        // augmenting path walks the whole chain back to a = 0. A recursive search would need
        // n frames of the thread stack here.
        let n = 200_000;
        let mut edges: Vec<(usize, usize)> = (0..n - 1).map(|i| (i, i + 1)).collect();
        edges.extend((0..n).map(|i| (i, i)));
        let pairs = max_bipartite_matching(n, n, &edges);
        assert_eq!(pairs.len(), n);
        assert!(pairs.iter().all(|&(b, a)| a == b), "every b must end on its own a");
    }

    #[test]
    fn max_bipartite_matching_with_more_copies_than_partners_stays_maximum() {
        // Many copies within tolerance on one side and few on the other: most roots fail.
        // Their stamps survive until an augmentation, and the count is still the maximum.
        let (n_b, n_a) = (400, 40);
        let edges: Vec<(usize, usize)> =
            (0..n_b).flat_map(|b| (0..n_a).map(move |a| (b, a))).collect();
        let pairs = max_bipartite_matching(n_b, n_a, &edges);
        assert_eq!(pairs.len(), n_a);
        let mut used_a = vec![false; n_a];
        for &(_, a) in &pairs {
            assert!(!std::mem::replace(&mut used_a[a], true));
        }
    }

    #[test]
    fn diff_self_of_stacked_copies_leaves_tier2_without_candidates() {
        // Positive: a drawing against itself is paired whole by signature (Tier 1), stacked
        // copies included, so Tier 2 collects no candidate and locks nothing. This is the path a
        // golden-bench self-diff of a large drawing takes; Tier 2 must add no work to it (#1239).
        let mut doc = CadDocument::new();
        for _ in 0..40 {
            doc.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 50.0))).unwrap();
            doc.add_entity(EntityType::Line(Line::from_coords(-60.0, 0.0, 0.0, 60.0, 0.0, 0.0)))
                .unwrap();
        }
        for i in 0..20 {
            for j in 0..20 {
                let (x, y) = (200.0 + 30.0 * i as f64, 30.0 * j as f64);
                doc.add_entity(EntityType::Circle(Circle::from_coords(x, y, 0.0, 10.0))).unwrap();
            }
        }
        let q_step = 1000.0;
        let (_, ents, _, _) =
            extract_diff_entities_aligned(&doc, None, "Model", false, None, q_step).unwrap();
        assert!(ents.len() >= 440, "stacked copies must each stay an entity: {}", ents.len());
        let tol = 1.0;
        let (matched_a, matched_b, pairs, _) = match_exact_diff_entities(&ents, &ents, tol);
        assert_eq!(pairs.len(), ents.len(), "self-diff must pair every entity in Tier 1");
        let (cand, budget) = collect_diff_candidates(
            [&ents, &ents], [&matched_a, &matched_b], 10.0, 10.0, tol,
        )
        .unwrap();
        assert!(cand.is_empty(), "self-diff reached Tier 2 with {} candidates", cand.len());
        assert_eq!(budget.bytes(), 0, "a self-diff must charge nothing for Tier 2");
        let (mut ma, mut mb) = (matched_a.clone(), matched_b.clone());
        let mut listed = Vec::new();
        let counts = lock_diff_pairs_within_tol(
            [&ents, &ents], &cand, tol, [&mut ma, &mut mb], &mut listed,
        )
        .unwrap();
        assert_eq!(counts, [0, 0]);
        assert!(listed.is_empty());

        // Negative: every stacked copy resized within tolerance changes its signature, so Tier 1
        // leaves the copies to Tier 2, where each still finds an in-tolerance partner and the
        // maximum matching locks all of them as unchanged.
        let mut resized = CadDocument::new();
        for _ in 0..40 {
            resized
                .add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 50.4)))
                .unwrap();
        }
        let mut stacked = CadDocument::new();
        for _ in 0..40 {
            stacked.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 50.0))).unwrap();
        }
        let (_, ents_a, _, _) =
            extract_diff_entities_aligned(&stacked, None, "Model", false, None, q_step).unwrap();
        let (_, ents_b, _, _) =
            extract_diff_entities_aligned(&resized, None, "Model", false, None, q_step).unwrap();
        let (matched_a, matched_b, pairs, _) = match_exact_diff_entities(&ents_a, &ents_b, tol);
        assert!(pairs.is_empty(), "a resize must not pass the signature tier: {pairs:?}");
        let (cand, budget) = collect_diff_candidates(
            [&ents_a, &ents_b], [&matched_a, &matched_b], 10.0, 10.0, tol,
        )
        .unwrap();
        assert_eq!(cand.len(), 40 * 40, "each resized copy sees every stacked copy");
        assert!(budget.bytes() >= 40 * 40 * std::mem::size_of::<DiffCandidate>());
        assert!(cand.iter().all(|c| c.within), "a 0.4 resize is within tol 1");
        let (mut ma, mut mb) = (matched_a, matched_b);
        let mut listed = Vec::new();
        let [locked, _] = lock_diff_pairs_within_tol(
            [&ents_a, &ents_b], &cand, tol, [&mut ma, &mut mb], &mut listed,
        )
        .unwrap();
        assert_eq!(locked, 40);
        assert!(ma.iter().chain(mb.iter()).all(|&m| m));
    }

    #[test]
    fn diff_probe_never_rules_out_a_pair_within_tolerance() {
        // Positive: shapes moved, resized, restarted and reversed within tolerance keep every
        // pair `diff_geom_within_tol` accepts; the probe gate must let each of them through.
        let tol = 1.0;
        let closed = |pts: &[(f64, f64)]| {
            let mut p = LwPolyline::new();
            p.is_closed = true;
            for &(x, y) in pts {
                p.add_point(Vector2::new(x, y));
            }
            EntityType::LwPolyline(p)
        };
        let open = |pts: &[(f64, f64)]| {
            let mut p = LwPolyline::new();
            for &(x, y) in pts {
                p.add_point(Vector2::new(x, y));
            }
            EntityType::LwPolyline(p)
        };
        let square = [(0.0, 0.0), (1000.0, 0.0), (1000.0, 1000.0), (0.0, 1000.0)];
        let mut a = CadDocument::new();
        let mut b = CadDocument::new();
        a.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 500.0, 0.0, 0.0))).unwrap();
        // Reversed and each end moved 0.7 in opposite directions.
        b.add_entity(EntityType::Line(Line::from_coords(500.0, 0.7, 0.0, 0.0, -0.7, 0.0))).unwrap();
        a.add_entity(EntityType::Circle(Circle::from_coords(3000.0, 0.0, 0.0, 80.0))).unwrap();
        b.add_entity(EntityType::Circle(Circle::from_coords(3000.6, 0.6, 0.0, 80.3))).unwrap();
        a.add_entity(closed(&square)).unwrap();
        // Starts at another vertex, runs the other way, each vertex off by up to 0.9.
        b.add_entity(closed(&[(0.9, 0.0), (0.0, 999.1), (1000.0, 1000.9), (999.1, 0.0)])).unwrap();
        a.add_entity(open(&[(5000.0, 0.0), (5400.0, 300.0), (5800.0, 0.0)])).unwrap();
        b.add_entity(open(&[(5800.5, 0.5), (5400.0, 299.2), (5000.0, -0.6)])).unwrap();
        let (_, ents_a, _, _) =
            extract_diff_entities_aligned(&a, None, "Model", false, None, 1000.0).unwrap();
        let (_, ents_b, _, _) =
            extract_diff_entities_aligned(&b, None, "Model", false, None, 1000.0).unwrap();
        let mut within_pairs = 0;
        for ea in &ents_a {
            for eb in &ents_b {
                if diff_geom_within_tol(ea, eb, tol, true) {
                    within_pairs += 1;
                    assert!(
                        diff_probes_may_match(diff_within_probe(ea), diff_within_probe(eb), tol),
                        "{} {:?} vs {:?}: gate ruled out a pair within tol",
                        ea.etype, ea.bbox, eb.bbox
                    );
                }
            }
        }
        assert_eq!(within_pairs, 4, "every moved shape must still be within tol of its original");

        // Negative: a probe that is not a number, or a shape without one, rules nothing out.
        let p = |x: f64| Some(DiffProbe { at: [x, 0.0], reach: 1.0, slack: 0.0 });
        assert!(diff_probes_may_match(p(f64::NAN), p(1e9), tol));
        assert!(diff_probes_may_match(None, p(1e9), tol));
        assert!(diff_probes_may_match(p(0.0), p(1.0), tol), "exactly at tol stays in");
        assert!(!diff_probes_may_match(p(0.0), p(1.01), tol));
        // A box-judged shape allows √2 · tol between its centers, and no more.
        let boxed = |x: f64, y: f64| {
            Some(DiffProbe { at: [x, y], reach: std::f64::consts::SQRT_2, slack: 0.0 })
        };
        assert!(diff_probes_may_match(boxed(0.0, 0.0), boxed(1.0, 1.0), tol));
        assert!(!diff_probes_may_match(boxed(0.0, 0.0), boxed(1.0, 1.01), tol));
    }

    #[test]
    fn diff_probe_rounding_slack_follows_the_summed_points_not_the_mean() {
        // Review of #1576: a shape centered on the origin averages to about 0, yet each term of
        // the sum is as large as its farthest vertex, so the mean rounds by about `n · ε · R`. A
        // margin scaled by the means alone (≈ 0 here) let the gate drop regular polygons of
        // radius 1e5 to 1e6 moved by exactly `tol`, pairs main judges unchanged.
        let tol = 1e-3;
        let mut seed = 1239_u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut a, mut b) = (CadDocument::new(), CadDocument::new());
        for _ in 0..600 {
            let n = 3 + (next() * 38.0) as usize;
            let (radius, phase, heading) = (1e5 * (1.0 + 9.0 * next()), next() * TAU, next() * TAU);
            let (dx, dy) = (tol * heading.cos(), tol * heading.sin());
            let (mut pa, mut pb) = (LwPolyline::new(), LwPolyline::new());
            pa.is_closed = true;
            pb.is_closed = true;
            for i in 0..n {
                let t = phase + TAU * i as f64 / n as f64;
                let (x, y) = (radius * t.cos(), radius * t.sin());
                pa.add_point(Vector2::new(x, y));
                pb.add_point(Vector2::new(x + dx, y + dy));
            }
            a.add_entity(EntityType::LwPolyline(pa)).unwrap();
            b.add_entity(EntityType::LwPolyline(pb)).unwrap();
        }
        let (_, ents_a, _, _) =
            extract_diff_entities_aligned(&a, None, "Model", false, None, 1000.0).unwrap();
        let (_, ents_b, _, _) =
            extract_diff_entities_aligned(&b, None, "Model", false, None, 1000.0).unwrap();
        let mut within_pairs = 0;
        for ea in &ents_a {
            for eb in &ents_b {
                if diff_geom_within_tol(ea, eb, tol, true) {
                    within_pairs += 1;
                    assert!(
                        diff_probes_may_match(diff_within_probe(ea), diff_within_probe(eb), tol),
                        "{:?} vs {:?}: gate ruled out an origin-centered pair within tol",
                        diff_within_probe(ea), diff_within_probe(eb)
                    );
                }
            }
        }
        assert!(within_pairs >= 50, "only {within_pairs} polygons stayed within tol after the move");

        // The slack stays far below `tol`, so the gate still rules out a real move.
        let slack = diff_mean_slack(40, 1e6);
        assert!(slack < 1e-7 && slack > 0.0);
        let centered = |x: f64| Some(DiffProbe { at: [x, 0.0], reach: 1.0, slack });
        assert!(diff_probes_may_match(centered(0.0), centered(tol + 1e-10), tol));
        assert!(!diff_probes_may_match(centered(0.0), centered(1.01 * tol), tol));
        // Boundaries: an empty point list has no probe, a lone point at the origin has no slack,
        // and a non-finite coordinate gives a slack that rules nothing out.
        assert_eq!(diff_mean_slack(1, 0.0), 0.0);
        assert_eq!(diff_mean_slack(1, -0.0_f64.abs()), 0.0);
        assert!(diff_mean_slack(2, f64::INFINITY).is_infinite());
        let far = Some(DiffProbe { at: [1e300, 0.0], reach: 1.0, slack: f64::INFINITY });
        assert!(diff_probes_may_match(far, centered(0.0), tol));
    }

    #[test]
    fn diff_tier2_skips_the_tolerance_check_for_lines_shifted_past_tolerance() {
        // The #1239 shape: dense parallel hatch-like lines whose boxes overlap their neighbours',
        // shifted 5 units along themselves. Every line sees many candidates, but no probe lets a
        // pair through to the full check, and every candidate is outside tolerance.
        let (mut a, mut b) = (CadDocument::new(), CadDocument::new());
        for i in 0..60 {
            let y = 0.5 * i as f64;
            a.add_entity(EntityType::Line(Line::from_coords(0.0, y, 0.0, 1000.0, y, 0.0))).unwrap();
            b.add_entity(EntityType::Line(Line::from_coords(5.0, y, 0.0, 1005.0, y, 0.0))).unwrap();
        }
        let (_, ents_a, _, _) =
            extract_diff_entities_aligned(&a, None, "Model", false, None, 1000.0).unwrap();
        let (_, ents_b, _, _) =
            extract_diff_entities_aligned(&b, None, "Model", false, None, 1000.0).unwrap();
        let tol = 1.0;
        let (matched_a, matched_b, pairs, _) = match_exact_diff_entities(&ents_a, &ents_b, tol);
        assert!(pairs.is_empty());
        let (cand, _budget) = collect_diff_candidates(
            [&ents_a, &ents_b], [&matched_a, &matched_b], 10.0, 10.0, tol,
        )
        .unwrap();
        assert!(cand.len() >= 60 * 20, "neighbours within search_tol must be candidates: {}", cand.len());
        assert!(cand.iter().all(|c| !c.within));
        let probed = cand
            .iter()
            .filter(|c| {
                let (bi, ai) = c.pair();
                diff_probes_may_match(diff_within_probe(&ents_a[ai]), diff_within_probe(&ents_b[bi]), tol)
            })
            .count();
        assert_eq!(probed, 0, "a 5-unit shift must never reach the full tolerance check");
    }

    #[test]
    fn diff_tier2_over_budget_is_a_structured_error_not_an_oom() {
        let mut stacked = CadDocument::new();
        let mut resized = CadDocument::new();
        for _ in 0..30 {
            stacked.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 50.0))).unwrap();
            resized.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 50.4))).unwrap();
        }
        let (_, ents_a, _, _) =
            extract_diff_entities_aligned(&stacked, None, "Model", false, None, 1000.0).unwrap();
        let (_, ents_b, _, _) =
            extract_diff_entities_aligned(&resized, None, "Model", false, None, 1000.0).unwrap();
        let tol = 1.0;
        let (matched_a, matched_b, _, _) = match_exact_diff_entities(&ents_a, &ents_b, tol);
        let err = crate::memory_budget::with_test_limit(1, || {
            collect_diff_candidates([&ents_a, &ents_b], [&matched_a, &matched_b], 10.0, 10.0, tol)
        })
        .unwrap_err();
        let err = String::from(err);
        assert!(err.contains("diff Tier 2 candidates"), "{err}");

        let (cand, _budget) = collect_diff_candidates(
            [&ents_a, &ents_b], [&matched_a, &matched_b], 10.0, 10.0, tol,
        )
        .unwrap();
        assert_eq!(cand.iter().filter(|c| c.within).count(), 30 * 30);
        let (mut ma, mut mb) = (matched_a.clone(), matched_b.clone());
        let err = crate::memory_budget::with_test_limit(1, || {
            lock_diff_pairs_within_tol(
                [&ents_a, &ents_b], &cand, tol, [&mut ma, &mut mb], &mut Vec::new(),
            )
        })
        .unwrap_err();
        let err = String::from(err);
        assert!(err.contains("diff Tier 2 matching"), "{err}");
        assert!(ma.iter().chain(mb.iter()).all(|&m| !m), "a refused matching locks nothing");
        assert!(
            diff_matching_bytes(900, 30, 30) >= 900 * (std::mem::size_of::<(usize, usize)>() + 8),
            "edges and adjacency are both charged"
        );
        // Peak budget also covers worst-case augmenting-path `stack` (`(b, pos)`) and `path` (`a`).
        let no_edge_bytes = diff_matching_bytes(0, 100, 100);
        let base_no_stack_path = 101
            * (3 * std::mem::size_of::<usize>()
                + std::mem::size_of::<Option<usize>>()
                + std::mem::size_of::<(usize, usize)>())
            + 100 * (std::mem::size_of::<usize>() + std::mem::size_of::<Option<usize>>());
        assert!(
            no_edge_bytes
                >= base_no_stack_path
                    + 101 * std::mem::size_of::<(usize, usize)>()
                    + 100 * std::mem::size_of::<usize>(),
            "stack and path peak bytes must be included: {no_edge_bytes} < expected"
        );
    }

    #[test]
    fn diff_tier2_pairs_concentric_shapes_by_shape_not_entity_order() {
        let pa = temp_dxf_path("concentric_a");
        let pb = temp_dxf_path("concentric_b");
        let _guard = TempGuard(vec![pa.clone(), pb.clone()]);
        let circles = |radii: [f64; 2]| {
            let mut doc = CadDocument::new();
            for r in radii {
                doc.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, r))).unwrap();
            }
            doc
        };
        let rects = |sizes: [(f64, f64); 2]| {
            let mut doc = CadDocument::new();
            for (w, h) in sizes {
                let mut outline = LwPolyline::new();
                outline.is_closed = true;
                for (x, y) in [(-w, -h), (w, -h), (w, h), (-w, h)] {
                    outline.add_point(Vector2::new(0.5 * x, 0.5 * y));
                }
                doc.add_entity(EntityType::LwPolyline(outline)).unwrap();
            }
            doc
        };
        let run = |a: &CadDocument, b: &CadDocument, tol: Option<f64>| {
            DxfWriter::new(a).write_to_file(&pa).unwrap();
            DxfWriter::new(b).write_to_file(&pb).unwrap();
            let o = diff_impl_opts(
                pa.to_str().unwrap(), pb.to_str().unwrap(), "Model", false, tol, None, None, false,
            )
            .unwrap();
            ((o.unchanged, o.modified, o.added, o.removed), o)
        };
        let orders = |[x, y]: [f64; 2]| [[x, y], [y, x]];
        let size_orders = |[x, y]: [(f64, f64); 2]| [[x, y], [y, x]];
        for a in orders([100.0, 300.0]) {
            for b in orders([100.5, 300.5]) {
                // Both concentric pairs are within --tol 1, whatever order the files list them in.
                let (counts, _) = run(&circles(a), &circles(b), Some(1.0));
                assert_eq!(counts, (2, 0, 0, 0), "A={a:?} B={b:?}");
            }
            for b in orders([105.0, 300.5]) {
                // A real 5-unit resize is still reported, and the in-tolerance pair is kept.
                let (counts, _) = run(&circles(a), &circles(b), Some(1.0));
                assert_eq!(counts, (1, 1, 0, 0), "A={a:?} B={b:?}");
            }
            for b in orders([105.0, 305.0]) {
                let (counts, _) = run(&circles(a), &circles(b), Some(1.0));
                assert_eq!(counts, (0, 2, 0, 0), "A={a:?} B={b:?}");
            }
        }
        for a in size_orders([(10000.0, 8000.0), (9600.0, 7600.0)]) {
            for b in size_orders([(10001.2, 8001.2), (9601.2, 7601.2)]) {
                let (counts, _) = run(&rects(a), &rects(b), Some(1.0));
                assert_eq!(counts, (2, 0, 0, 0), "A={a:?} B={b:?}");
            }
            for b in size_orders([(10010.0, 8010.0), (9601.2, 7601.2)]) {
                let (counts, _) = run(&rects(a), &rects(b), Some(1.0));
                assert_eq!(counts, (1, 1, 0, 0), "A={a:?} B={b:?}");
            }
        }
        // Outside every tolerance the nearer shape is the partner: r100.33 pairs with r100.4,
        // so the circle reported removed is r100 in either order of A.
        for a in orders([100.0, 100.4]) {
            let mut b = CadDocument::new();
            b.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 100.33))).unwrap();
            let (counts, out) = run(&circles(a), &b, None);
            assert_eq!((counts.0 + counts.1, counts.2, counts.3), (1, 0, 1), "A={a:?}");
            let removed: Vec<_> = out.changes.iter().filter(|c| c.status == "removed").collect();
            assert_eq!(removed.len(), 1);
            assert!((removed[0].bbox[2] - 100.0).abs() < 1e-6, "A={a:?} removed={:?}", removed[0].bbox);
        }
    }

    #[test]
    fn test_audit_bounded_leader_binding_and_filters() {
        let mut doc = CadDocument::new();
        // Sheet boundary 1000x800 (4 open border edges so centroid (500,400) is 400mm from borders)
        for (x0, y0, x1, y1) in [
            (0.0, 0.0, 1000.0, 0.0),
            (1000.0, 0.0, 1000.0, 800.0),
            (1000.0, 800.0, 0.0, 800.0),
            (0.0, 800.0, 0.0, 0.0),
        ] {
            let mut fl = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            fl.common.layer = "FRAME".to_string();
            doc.add_entity(EntityType::Line(fl)).unwrap();
        }

        // Small isolated room on WALL layer
        let mut room = LwPolyline::new();
        room.common.layer = "WALL".to_string();
        room.is_closed = true;
        for (x, y) in [(100.0, 100.0), (300.0, 100.0), (300.0, 200.0), (100.0, 200.0)] {
            room.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(room)).unwrap();

        // Floating leader near (500, 400) far from any text or distant geometry (>300 units)
        let mut ld = Leader::new();
        ld.common.layer = "ANNO".to_string();
        ld.vertices = vec![Vector3::new(500.0, 400.0, 0.0), Vector3::new(510.0, 410.0, 0.0)];
        doc.add_entity(EntityType::Leader(Box::new(ld))).unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("FAR_TITLE_TEXT".to_string(), Vector3::new(920.0, 40.0, 0.0))
                .with_height(4.0)),
        ))
        .unwrap();

        let out = audit_doc_filtered(&doc, "Model", false, None, None, &[]).unwrap();
        assert_eq!(out.leader_bindings.len(), 1);
        assert!(out.leader_bindings[0].text.is_empty(), "must not force-bind far text 500mm away");
        assert!(out.leader_bindings[0].target_handle.is_none(), "must not force-bind distant geometry");

        let wall_only = audit_doc_filtered(
            &doc,
            "Model",
            false,
            None,
            Some([90.0, 90.0, 310.0, 210.0]),
            &["wall".to_string()],
        )
        .unwrap();
        assert_eq!(wall_only.closed_loops_count, 1);
        assert!((wall_only.total_net_area_cad.unwrap() - 20_000.0).abs() < 1.0);
    }

    #[test]
    fn test_audit_area_checks_honor_declared_cm_unit_note() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // header says mm, but text says cm
        let mut poly = LwPolyline::new();
        poly.is_closed = true;
        // 100 x 50 cm = 5000 cm2 = 0.50 m2
        for (x, y) in [(0.0, 0.0), (100.0, 0.0), (100.0, 50.0), (0.0, 50.0)] {
            poly.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("说明：其余尺寸均以cm计".to_string(), Vector3::new(0.0, 70.0, 0.0))
                .with_height(3.0)),
        ))
        .unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("开挖面积 0.50m²".to_string(), Vector3::new(50.0, 25.0, 0.0))
                .with_height(3.0)),
        ))
        .unwrap();
        let out = audit_doc_filtered(&doc, "Model", false, None, None, &[]).unwrap();
        assert_eq!(out.area_checks.len(), 1);
        assert_eq!(out.area_checks[0].status, "match");
        assert_eq!(out.area_checks[0].matched_loop_area_m2, Some(0.5));
    }

    #[test]
    fn test_diff_detects_attrib_ole_multileader_tolerance_and_sub_decimeter_metric_edits() {
        use acadrust::compound_file::BinaryRecord;
        use acadrust::entities::{AttributeEntity, MultiLeader, Ole2Frame, Tolerance};
        use acadrust::entities::multileader::{LeaderContentType, LeaderLine, LeaderRoot};
        let dir = std::env::temp_dir().join(format!("cadpeek_v10_diff_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let pa = dir.join("a.dxf");
        let pb = dir.join("b.dxf");

        let make_doc = |kva: &str, ml_txt: &str, tol_txt: &str, ole_bytes: Vec<u8>, base_x: f64| {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 6; // meters
            let mut blk = BlockRecord::new("XFMR");
            let bh = doc.allocate_handle();
            blk.handle = bh;
            blk.block_entity_handle = doc.allocate_handle();
            blk.block_end_handle = doc.allocate_handle();
            blk.base_point = Vector3::new(base_x, 0.0, 0.0);
            doc.block_records.add(blk).unwrap();
            let mut rect = LwPolyline::new();
            rect.common.owner_handle = bh;
            rect.is_closed = true;
            rect.vertices = vec![
                LwVertex::from_coords(0.0, 0.0),
                LwVertex::from_coords(2.0, 0.0),
                LwVertex::from_coords(2.0, 2.0),
                LwVertex::from_coords(0.0, 2.0),
            ];
            doc.add_entity(EntityType::LwPolyline(rect)).unwrap();

            let mut ins = Insert::new("XFMR", Vector3::new(2.0, 2.0, 0.0));
            let mut att = AttributeEntity::new("CAP".to_string(), kva.to_string());
            att.insertion_point = Vector3::new(2.5, 2.5, 0.0);
            att.common.layer = "E-XFMR".to_string();
            ins.attributes.push(att);
            doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

            let mut ml = MultiLeader::default();
            ml.content_type = LeaderContentType::MText;
            ml.context.has_text_contents = true;
            ml.context.text_string = ml_txt.to_string();
            ml.context.text_location = Vector3::new(6.0, 6.0, 0.0);
            ml.context.leader_roots = vec![LeaderRoot {
                lines: vec![LeaderLine {
                    points: vec![Vector3::new(5.0, 5.0, 0.0), Vector3::new(6.0, 6.0, 0.0)],
                    ..Default::default()
                }],
                ..Default::default()
            }];
            doc.add_entity(EntityType::MultiLeader(Box::new(ml))).unwrap();

            let mut tol = Tolerance::default();
            tol.text = tol_txt.to_string();
            tol.insertion_point = Vector3::new(10.0, 4.0, 0.0);
            doc.add_entity(EntityType::Tolerance(Box::new(tol))).unwrap();

            let mut ole = Ole2Frame::default();
            ole.source_application = "Excel.Sheet.8".to_string();
            ole.upper_left_corner = Vector3::new(12.0, 8.0, 0.0);
            ole.lower_right_corner = Vector3::new(16.0, 2.0, 0.0);
            ole.storage.leading_records = vec![BinaryRecord {
                sequence: 1,
                data: ole_bytes,
            }];
            doc.add_entity(EntityType::Ole2Frame(Box::new(ole))).unwrap();
            doc
        };

        let doc_a = make_doc("630kVA", "NOTE-A", "{\\Fgdt;g}%%v0.02%%vA", b"ROW1=10".to_vec(), 0.0);
        let doc_b = make_doc("1000kVA", "NOTE-B", "{\\Fgdt;g}%%v0.01%%vA", b"ROW1=99".to_vec(), 0.03);
        DxfWriter::new(&doc_a).write_to_file(&pa).unwrap();
        DxfWriter::new(&doc_b).write_to_file(&pb).unwrap();

        let out = diff_impl_opts(pa.to_str().unwrap(), pb.to_str().unwrap(), "Model", false, None, None, None, false).unwrap();
        assert_eq!(
            out.unchanged,
            0,
            "all 4 entities changed attributes/payload/0.03m base_point! modified={} added={} removed={} changes={:?}",
            out.modified,
            out.added,
            out.removed,
            out.changes.iter().map(|c| (c.entity_type.clone(), c.status, c.detail.clone())).collect::<Vec<_>>()
        );
        assert!(out.modified >= 3, "expected modified semantic/metric hits, got {:?}", out.changes.len());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_reads_a_stored_caret_j_as_the_row_break_of_a_tolerance() {
        let dir = tempfile::tempdir().unwrap();
        let save = |name: &str, text: &str| {
            let mut doc = CadDocument::new();
            let mut tol = acadrust::entities::Tolerance::default();
            tol.text = text.to_string();
            doc.add_entity(EntityType::Tolerance(Box::new(tol))).unwrap();
            let path = dir.path().join(name);
            DxfWriter::new(&doc).write_to_file(&path).unwrap();
            path
        };
        let stored = save("stored.dxf", "%%v0.02%%vA^J%%v0.01%%vB");
        let control = save("control.dxf", "%%v0.02%%vA\n%%v0.01%%vB");
        let one_row = save("one_row.dxf", "%%v0.02%%vA %%v0.01%%vB");
        let diff = |b: &std::path::Path| {
            diff_impl_opts(stored.to_str().unwrap(), b.to_str().unwrap(), "Model", false, None, None, None, false)
                .unwrap()
        };
        assert_eq!((diff(&control).unchanged, diff(&control).changes.len()), (1, 0));
        assert_eq!(diff(&one_row).unchanged, 0);
    }

    #[test]
    fn test_diff_detects_hatch_edit_and_audit_anomaly_class() {
        let dir = std::env::temp_dir().join(format!("cadpeek_hatch_cls_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let pa = dir.join("ha.dxf");
        let pb = dir.join("hb.dxf");

        let make_hatch_doc = |pat_name: &str, max_x: f64| {
            let mut doc = CadDocument::new();
            let mut hatch = acadrust::entities::Hatch::new();
            hatch.common.layer = "H-AREA".to_string();
            hatch.pattern.name = pat_name.to_string();
            let mut path = acadrust::entities::BoundaryPath::new();
            path.flags = acadrust::entities::BoundaryPathFlags::POLYLINE;
            let hp = acadrust::entities::hatch::PolylineEdge::new(
                vec![
                    acadrust::types::Vector2::new(0.0, 0.0),
                    acadrust::types::Vector2::new(max_x, 0.0),
                    acadrust::types::Vector2::new(max_x, 5.0),
                    acadrust::types::Vector2::new(0.0, 5.0),
                ],
                true,
            );
            path.edges.push(acadrust::entities::BoundaryEdge::Polyline(hp));
            hatch.paths.push(path);
            doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();

            let mut d1 = acadrust::entities::DimensionLinear::new(
                Vector3::new(0.0, 10.0, 0.0),
                Vector3::new(100.0, 10.0, 0.0),
            );
            d1.base.text = "200".to_string();
            doc.add_entity(EntityType::Dimension(Box::new(acadrust::entities::Dimension::Linear(d1)))).unwrap();

            let mut d2 = acadrust::entities::DimensionLinear::new(
                Vector3::new(0.0, 20.0, 0.0),
                Vector3::new(50.0, 20.0, 0.0),
            );
            d2.base.text = "3.0~4.0m".to_string();
            doc.add_entity(EntityType::Dimension(Box::new(acadrust::entities::Dimension::Linear(d2)))).unwrap();
            doc
        };

        let doc_a = make_hatch_doc("SOLID", 10.0);
        let doc_b = make_hatch_doc("ANSI31", 12.0);
        DxfWriter::new(&doc_a).write_to_file(&pa).unwrap();
        DxfWriter::new(&doc_b).write_to_file(&pb).unwrap();

        let out = diff_impl_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert!(
            out.changes.iter().any(|c| c.entity_type == "HATCH" && c.status == "modified"),
            "expected HATCH diff modified, got {:?}",
            out.changes.iter().map(|c| (&c.entity_type, &c.status, &c.detail)).collect::<Vec<_>>()
        );

        let audit = audit_impl_ex(pa.to_str().unwrap(), "Model", false, 0.5).unwrap();
        let mismatch = audit.dim_anomalies.iter().find(|a| a.shown == "200");
        assert_eq!(mismatch.map(|a| a.anomaly_class), Some("numeric_scale_mismatch"));
        let schematic = audit.schematic_dim_notes.iter().find(|a| a.shown == "3.0~4.0m");
        assert_eq!(schematic.map(|a| a.anomaly_class), Some("schematic_or_range_note"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_ratio_uses_the_inclusive_snap_band_on_the_raw_ratio() {
        // Both band endpoints around a valid scale agree with snapping (1.95 / 2 rounds past 2.5%).
        for r in [1.95, 2.05, 195.0 / 100.0, 205.0 / 100.0] {
            assert_eq!(crate::scale_consensus::snap_dimension_scale_ratio(r), Some(2.0));
            assert!(override_ratio_matches_valid_scale(r, &[2.0]), "r={r}");
        }
        assert!(override_ratio_matches_valid_scale(3.9, &[4.0]));
        assert!(!override_ratio_matches_valid_scale(1.9499, &[2.0]));
        assert!(!override_ratio_matches_valid_scale(2.0501, &[2.0]));
        // Identity uses the same inclusive band as every other scale.
        assert!(override_ratio_matches_valid_scale(0.975, &[]));
        assert!(override_ratio_matches_valid_scale(1.025, &[]));
        assert!(!override_ratio_matches_valid_scale(1.0251, &[]));
        // Enlargements: 0.0145 is 45% off 0.01, and 0.001 is exactly the valid scale.
        assert!(!override_ratio_matches_valid_scale(0.0145, &[0.01]));
        assert!(override_ratio_matches_valid_scale(0.001, &[0.001]));
        assert!(!override_ratio_matches_valid_scale(0.0014, &[0.001]));
        // Degenerate inputs never match.
        assert!(!override_ratio_matches_valid_scale(f64::NAN, &[1.0]));
        assert!(!override_ratio_matches_valid_scale(0.0, &[0.0]));
        assert!(!override_ratio_matches_valid_scale(-2.0, &[2.0]));
    }

    #[test]
    fn audit_override_match_agrees_with_the_snapped_scale_at_band_edges() {
        const C: &str = "*LayerNameForDynamicConstraint";
        // (layer, shown, span): constraint dimensions vote the scale; the rest are overrides.
        fn audit(tag: &str, dims: &[(&str, &str, f64)]) -> AuditOutcome {
            let p = temp_dxf_path(tag);
            let _guard = TempGuard(vec![p.clone()]);
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4;
            let mut constraint_layer = acadrust::tables::Layer::new(C);
            constraint_layer.handle = doc.allocate_handle();
            doc.layers.add(constraint_layer).unwrap();
            for (i, &(layer, shown, span)) in dims.iter().enumerate() {
                let y = 100.0 * i as f64;
                let mut d = acadrust::entities::DimensionLinear::horizontal(
                    Vector3::new(0.0, y, 0.0),
                    Vector3::new(span, y, 0.0),
                );
                d.definition_point = Vector3::new(0.0, y + 20.0, 0.0);
                d.base.actual_measurement = span;
                d.base.text = shown.to_string();
                d.base.common.layer = layer.into();
                doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(d)))).unwrap();
            }
            DxfWriter::new(&doc).write_to_file(&p).unwrap();
            audit_impl_ex(p.to_str().unwrap(), "Model", false, 0.5).unwrap()
        }
        let shown_flagged = |out: &AuditOutcome| {
            let mut v: Vec<String> = out.dim_anomalies.iter().map(|a| a.shown.clone()).collect();
            v.sort();
            v
        };

        // Scale 2: 195 / 100 and 205 / 100 are the band edges; 194 / 100 is 3% off.
        let reduced = audit(
            "snap_band_edges",
            &[
                (C, "200", 100.0),
                (C, "200", 100.0),
                (C, "200", 100.0),
                ("0", "195", 100.0),
                ("0", "205", 100.0),
                ("0", "194", 100.0),
            ],
        );
        assert_eq!(reduced.inferred_scale, Some(2.0));
        assert_eq!(shown_flagged(&reduced), vec!["194".to_string()]);
        assert_eq!(reduced.dim_anomalies[0].kind, "manual_override_mismatch");
        assert_eq!(reduced.dim_anomalies[0].ratio, Some(1.94));

        // Scale 0.01: 1.45 / 100 = 0.0145 was rounded to 0.01 before the match.
        let enlarged = audit(
            "snap_band_enlarged",
            &[(C, "1", 100.0), (C, "1", 100.0), ("0", "1.45", 100.0), ("0", "1.02", 100.0)],
        );
        assert_eq!(enlarged.inferred_scale, Some(0.01));
        assert_eq!(shown_flagged(&enlarged), vec!["1.45".to_string()]);
        // The emitted ratio keeps its significant digits: 2 decimals printed the mismatch as 0.01,
        // i.e. exactly the valid scale it was reported against.
        assert_eq!(enlarged.dim_anomalies[0].ratio, Some(0.0145));

        // Scale 0.001: every ratio near it used to round to 0.0 and always mismatch.
        let tiny = audit(
            "snap_band_tiny",
            &[(C, "0.1", 100.0), (C, "0.1", 100.0), ("0", "0.1", 100.0), ("0", "0.2", 100.0)],
        );
        assert_eq!(tiny.inferred_scale, Some(0.001));
        assert_eq!(shown_flagged(&tiny), vec!["0.2".to_string()]);
        assert_eq!(tiny.dim_anomalies[0].ratio, Some(0.002));
    }

    #[test]
    fn test_audit_detects_numeric_tamper_inside_schematic_filename() {
        let dir = std::env::temp_dir().join(format!(
            "cadpeek_audit_schematic_tamper_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("8#开挖支护程序示意图.dxf");

        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("8#开挖支护程序示意图".to_string(), Vector3::new(0.0, 200.0, 0.0))
                .with_height(10.0)),
        ))
        .unwrap();

        let mut desc_dim = acadrust::entities::DimensionLinear::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(40.7, 0.0, 0.0),
        );
        desc_dim.base.text = "支护滞后10～15m".to_string();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(desc_dim))))
            .unwrap();

        let mut tamper_dim = acadrust::entities::DimensionLinear::new(
            Vector3::new(0.0, 100.0, 0.0),
            Vector3::new(845.0, 100.0, 0.0),
        );
        tamper_dim.base.text = "950".to_string();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(tamper_dim))))
            .unwrap();

        DxfWriter::new(&doc).write_to_file(&p).unwrap();

        let out = audit_impl_ex(p.to_str().unwrap(), "auto", false, 0.5).unwrap();
        let tamper = out.dim_anomalies.iter().find(|a| a.shown == "950");
        assert!(
            tamper.is_some(),
            "numeric tamper '950' inside *示意图* file must be flagged, got anomalies={:?}",
            out.dim_anomalies.iter().map(|a| &a.shown).collect::<Vec<_>>()
        );
        assert_eq!(tamper.unwrap().anomaly_class, "numeric_scale_mismatch");
        assert!(
            out.schematic_dim_notes
                .iter()
                .any(|n| n.shown == "支护滞后10～15m" && n.anomaly_class == "schematic_or_range_note")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_diff_detects_minsert_grid_and_canonical_block_change() {
        let dir = std::env::temp_dir().join(format!(
            "cadpeek_diff_minsert_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let pa = dir.join("bolts_6.dxf");
        let pb = dir.join("bolts_10.dxf");

        let make_bolt_doc = |rows: u16, cols: u16| -> CadDocument {
            let mut doc = CadDocument::new();
            let mut blk = BlockRecord::new("BOLT");
            let bh = doc.allocate_handle();
            blk.handle = bh;
            blk.block_entity_handle = doc.allocate_handle();
            blk.block_end_handle = doc.allocate_handle();
            doc.block_records.add(blk).unwrap();
            let mut c = Circle::from_coords(0.0, 0.0, 0.0, 5.0);
            c.common.owner_handle = bh;
            doc.add_entity(EntityType::Circle(c)).unwrap();

            let mut ins = Insert::new("BOLT", Vector3::new(100.0, 100.0, 0.0));
            ins.row_count = rows;
            ins.column_count = cols;
            ins.row_spacing = 50.0;
            ins.column_spacing = 50.0;
            doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
            doc
        };

        DxfWriter::new(&make_bolt_doc(2, 3)).write_to_file(&pa).unwrap();
        DxfWriter::new(&make_bolt_doc(2, 5)).write_to_file(&pb).unwrap();

        let out = diff_impl_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert!(
            !out.changes.is_empty(),
            "MINSERT 2x3 (6 bolts) vs 2x5 (10 bolts) must not diff as identical"
        );
        assert!(
            out.changes.iter().any(|c| c.entity_type == "INSERT"),
            "expected INSERT change for MINSERT grid edit, got {:?}",
            out.changes.iter().map(|c| (&c.entity_type, &c.status, &c.detail)).collect::<Vec<_>>()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_dn_canonical_loop_invariance_and_spline_internal_warp() {
        use acadrust::entities::{LwPolyline, LwVertex, Spline};
        use acadrust::io::dxf::DxfWriter;
        use acadrust::types::{Vector2, Vector3};
        use std::time::{SystemTime, UNIX_EPOCH};

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("cadpeek_dn_spline_{ts}"));
        let _ = fs::create_dir_all(&dir);

        // 1. Closed bulge-loop: CCW vs CW + cyclic vertex shift -> 0 diff changes under D_n invariance
        let mut d_ccw = CadDocument::new();
        let mut p1 = LwPolyline::new();
        p1.is_closed = true;
        p1.vertices = vec![
            LwVertex::with_bulge(Vector2::new(0.0, 0.0), 0.0),
            LwVertex::with_bulge(Vector2::new(100.0, 0.0), 0.5),
            LwVertex::with_bulge(Vector2::new(100.0, 60.0), 0.0),
            LwVertex::with_bulge(Vector2::new(0.0, 60.0), 0.0),
        ];
        d_ccw.add_entity(EntityType::LwPolyline(p1)).unwrap();

        let mut d_cw_shifted = CadDocument::new();
        let mut p2 = LwPolyline::new();
        p2.is_closed = true;
        // Reversed winding + cyclically shifted start vertex: edge (100,60)->(100,0) carries bulge -0.5
        p2.vertices = vec![
            LwVertex::with_bulge(Vector2::new(100.0, 60.0), -0.5),
            LwVertex::with_bulge(Vector2::new(100.0, 0.0), 0.0),
            LwVertex::with_bulge(Vector2::new(0.0, 0.0), 0.0),
            LwVertex::with_bulge(Vector2::new(0.0, 60.0), 0.0),
        ];
        d_cw_shifted.add_entity(EntityType::LwPolyline(p2)).unwrap();

        let p_ccw = dir.join("ccw.dxf");
        let p_cw = dir.join("cw.dxf");
        DxfWriter::new(&d_ccw).write_to_file(&p_ccw).unwrap();
        DxfWriter::new(&d_cw_shifted).write_to_file(&p_cw).unwrap();
        let diff_loop = diff_impl_opts(
            p_ccw.to_str().unwrap(),
            p_cw.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert!(
            diff_loop.changes.is_empty(),
            "D_n canonical orbit must ignore winding + cyclic shift, got {} changes: {:?}",
            diff_loop.changes.len(),
            diff_loop.changes.iter().map(|c| (&c.entity_type, &c.status, &c.detail)).collect::<Vec<_>>()
        );

        // 2. Open SPLINE with identical endpoints & bbox but internal warp -> MUST detect change
        let make_spline_doc = |c1: (f64, f64), c2: (f64, f64)| -> CadDocument {
            let mut d = CadDocument::new();
            let mut sp = Spline::new();
            sp.degree = 3;
            sp.control_points = vec![
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(c1.0, c1.1, 0.0),
                Vector3::new(c2.0, c2.1, 0.0),
                Vector3::new(100.0, 100.0, 0.0),
            ];
            sp.knots = vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
            d.add_entity(EntityType::Spline(Box::new(sp))).unwrap();
            d
        };
        let p_s1 = dir.join("sp1.dxf");
        let p_s2 = dir.join("sp2.dxf");
        DxfWriter::new(&make_spline_doc((20.0, 95.0), (80.0, 5.0)))
            .write_to_file(&p_s1)
            .unwrap();
        DxfWriter::new(&make_spline_doc((20.0, 5.0), (80.0, 95.0)))
            .write_to_file(&p_s2)
            .unwrap();
        let diff_sp = diff_impl_opts(
            p_s1.to_str().unwrap(),
            p_s2.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert!(
            !diff_sp.changes.is_empty(),
            "Internal SPLINE warp with identical endpoints must be detected"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_wave1a_audit_paperspace_isolates_paper_and_viewport_model_areas() {
        use acadrust::entities::{LwPolyline, LwVertex, Viewport};
        use acadrust::types::Vector2;
        use acadrust::{CadDocument, DxfWriter, EntityType};

        let mut doc = CadDocument::new();
        // Model space: 100x100 square (area = 10_000)
        let mut m_rect = LwPolyline::new();
        m_rect.is_closed = true;
        m_rect.vertices = vec![
            LwVertex::new(Vector2::new(0.0, 0.0)),
            LwVertex::new(Vector2::new(100.0, 0.0)),
            LwVertex::new(Vector2::new(100.0, 100.0)),
            LwVertex::new(Vector2::new(0.0, 100.0)),
        ];
        doc.add_entity(EntityType::LwPolyline(m_rect)).unwrap();

        // Paper space (*Paper_Space): 20x10 border (area = 200) + Viewport looking at Model space
        let mut p_rect = LwPolyline::new();
        p_rect.is_closed = true;
        p_rect.vertices = vec![
            LwVertex::new(Vector2::new(0.0, 0.0)),
            LwVertex::new(Vector2::new(20.0, 0.0)),
            LwVertex::new(Vector2::new(20.0, 10.0)),
            LwVertex::new(Vector2::new(0.0, 10.0)),
        ];
        doc.add_paper_space_entity(EntityType::LwPolyline(p_rect)).unwrap();

        let mut vp = Viewport::new();
        vp.id = 2;
        vp.center = Vector3::new(10.0, 5.0, 0.0);
        vp.width = 18.0;
        vp.height = 8.0;
        vp.view_center = Vector3::new(50.0, 50.0, 0.0);
        vp.view_height = 120.0;
        doc.add_paper_space_entity(EntityType::Viewport(Box::new(vp)))
            .unwrap();

        let dir = std::env::temp_dir().join(format!(
            "cadpeek_wave1a_ps_audit_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dxf = dir.join("ps_iso.dxf");
        DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

        let out = audit_impl_opts_with_gap_tol(
            dxf.to_str().unwrap(),
            "Layout1",
            false,
            None,
            &[],
            None,
        )
        .expect("paperspace audit should succeed");

        let ps = out
            .paper_space_breakdown
            .as_ref()
            .expect("paper_space_breakdown must be populated on PaperSpace audit");
        let audit_net = out.total_net_area_cad.unwrap_or(0.0);
        assert!(
            (audit_net - 200.0).abs() < 1e-2,
            "PaperSpace audit total_net_area_cad must equal paper-only area (200), got {audit_net}"
        );
        let paper_net = ps.paper.total_net_area.unwrap_or(0.0);
        assert!(
            (paper_net - 200.0).abs() < 1e-2,
            "paper breakdown must equal 200, got {paper_net}"
        );
        assert!(
            ps.viewports
                .iter()
                .any(|vm| (vm.model.total_net_area.unwrap_or(0.0) - 10_000.0).abs() < 1.0),
            "viewports must separately report 10_000 model area: {:?}",
            ps.viewports
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_resolves_file_b_closure_only_in_request_scope() {
        // CADPEEK_XREF_SANDBOX and CADPEEK_XREF_ROOT are the only environment variables
        // current_xref_sandbox_policy reads; with either set, the child below may not resolve
        // in the request scope. The test only reads them.
        assert!(
            std::env::var_os("CADPEEK_XREF_SANDBOX").is_none() && std::env::var_os("CADPEEK_XREF_ROOT").is_none(),
            "this test needs the default XREF sandbox policy (child next to host); unset CADPEEK_XREF_SANDBOX and CADPEEK_XREF_ROOT"
        );
        use crate::cad_trace::{enter_identity_stats, IdentityCounter, IdentityStats};
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        // host.dxf attaches the empty child.dxf by a relative path; a.dxf has no XREF.
        DxfWriter::new(&CadDocument::new()).write_to_file(dir.join("child.dxf")).unwrap();
        let mut host = CadDocument::new();
        host.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0)))
            .unwrap();
        let mut child = BlockRecord::new("Child");
        child.flags.is_xref = true;
        child.xref_path = "child.dxf".to_string();
        host.block_records.add(child).unwrap();
        let host_path = dir.join("host.dxf");
        DxfWriter::new(&host).write_to_file(&host_path).unwrap();
        let mut plain = CadDocument::new();
        plain
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 0.0, 10.0, 0.0)))
            .unwrap();
        let a_path = dir.join("a.dxf");
        DxfWriter::new(&plain).write_to_file(&a_path).unwrap();
        let a_str = a_path.to_str().unwrap();
        let host_str = host_path.to_str().unwrap();
        let diff = || diff_impl_opts(a_str, host_str, "Model", false, None, None, None, false).unwrap();

        // Outside a request nothing reads file_b's identity: no version, closure or identity.
        let stats = std::sync::Arc::new(IdentityStats::default());
        let scope = enter_identity_stats(Some(stats.clone()));
        diff();
        drop(scope);
        for counter in [
            IdentityCounter::ChildParses,
            IdentityCounter::ChildHashes,
            IdentityCounter::IdentityComputes,
        ] {
            assert_eq!(stats.get(counter), 0, "{counter:?} outside a request");
        }

        // In file_b's request scope the closure is resolved once and the identity derived once.
        let stats = std::sync::Arc::new(IdentityStats::default());
        let scope = enter_identity_stats(Some(stats.clone()));
        let doc_id = crate::doc_loader::with_request_snapshot(host_str, || {
            diff();
            crate::doc_loader::request_doc_id(host_str)
        });
        drop(scope);
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 1);
        assert_eq!(stats.get(IdentityCounter::ChildParses), 1);
        let doc_id = doc_id.expect("the request recorded file_b's identity");
        assert!(doc_id.starts_with("v2:"), "{doc_id}");
    }

    #[test]
    fn scale_adaptive_topology_preserves_linear_homogeneity_and_small_local_rings() {
        // 1. Linear homogeneity across micro (1e-4), meter (1e0), mm (1e3), and GIS (1e7).
        for &k in &[1e-4_f64, 1.0, 1e3, 1e7] {
            let poly = vec![
                [0.0, 0.0],
                [10.0 * k, 0.0],
                [10.0 * k, 10.0 * k],
                [0.0, 10.0 * k],
                [0.0, 0.0],
            ];
            let dedup = dedup_closed_polygon(&poly);
            assert_eq!(dedup.len(), 4, "closed ring dedup failed at k={k}");

            let resampled = resample_curve_arclen(
                &[(0.0, 0.0), (10.0 * k, 0.0), (10.0 * k, 10.0 * k)],
                5,
            );
            assert_eq!(resampled.len(), 5, "resample failed at k={k}");
            assert!(
                ((resampled[2].0 - 10.0 * k).abs() / (10.0 * k)) < 1e-9,
                "resample midpoint x drift at k={k}"
            );

            let sim = Similarity2D::fit_two_pairs(
                (0.0, 0.0),
                (2.0 * k, 3.0 * k),
                (10.0 * k, 0.0),
                (12.0 * k, 3.0 * k),
            )
            .unwrap_or_else(|| panic!("Similarity2D::fit_two_pairs failed at k={k}"));
            assert!((sim.scale - 1.0).abs() < 1e-9, "scale drift at k={k}");
            let (ls, rms) = Similarity2D::fit_least_squares(&[
                ((0.0, 0.0), (2.0 * k, 3.0 * k)),
                ((10.0 * k, 0.0), (12.0 * k, 3.0 * k)),
                ((0.0, 10.0 * k), (2.0 * k, 13.0 * k)),
            ])
            .unwrap_or_else(|| panic!("Similarity2D::fit_least_squares failed at k={k}"));
            assert!((ls.scale - 1.0).abs() < 1e-9, "ls scale drift at k={k}");
            assert!(rms <= 1e-9 * k, "rms={rms} at k={k}");
        }

        // 2. Dual-tier anti-false-kill: small 5.96e-4 local ring situated at 1e7 GIS coordinates
        // must keep all 4 vertices intact (never collapsed by a sheet-level geom_eps).
        let base = 10_000_000.0_f64;
        let edge = 5.96e-4_f64;
        let tiny_gis_ring = vec![
            [base, base],
            [base + edge, base],
            [base + edge, base + edge],
            [base, base + edge],
            [base, base],
        ];
        let dedup_tiny = dedup_closed_polygon(&tiny_gis_ring);
        assert_eq!(
            dedup_tiny.len(),
            4,
            "5.96e-4 local ring at 1e7 coordinates must not be collapsed"
        );

        // 3. Micro-scale (1e-4) drawing diff detects a 5e-5 vertex shift as modified instead of
        // swallowing it under legacy clamped quantization (`q_step <= 100_000`).
        let tmp = tempfile::tempdir().unwrap();
        let mut doc_a = CadDocument::new();
        doc_a
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 1e-4, 0.0, 0.0,
            )))
            .unwrap();
        let mut doc_b = CadDocument::new();
        doc_b
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 1.5e-4, 0.0, 0.0,
            )))
            .unwrap();
        let pa = tmp.path().join("micro_a.dxf");
        let pb = tmp.path().join("micro_b.dxf");
        DxfWriter::new(&doc_a).write_to_file(&pa).unwrap();
        DxfWriter::new(&doc_b).write_to_file(&pb).unwrap();
        let out = diff_impl_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            false,
        )
        .expect("micro-scale diff succeeded");
        assert!(
            out.modified >= 1 || (out.added >= 1 && out.removed >= 1),
            "micro-scale 5e-5 shift must not collapse into unchanged: modified={}, added={}, removed={}, unchanged={}",
            out.modified,
            out.added,
            out.removed,
            out.unchanged
        );
        assert_eq!(out.unchanged, 0);
    }

    #[test]
    fn test_symbolic_formula_dim_lexer() {
        // Positive formula cases
        assert!(is_descriptive_or_range_dim("DN/2"));
        assert!(is_descriptive_or_range_dim("L/3"));
        assert!(is_descriptive_or_range_dim("H/4"));
        assert!(is_descriptive_or_range_dim("2*D"));
        assert!(is_descriptive_or_range_dim("D*2"));
        // Negative cases: part/axis codes and normal dimensions must NOT be treated as formulas
        assert!(!is_descriptive_or_range_dim("A-1"));
        assert!(!is_descriptive_or_range_dim("M-20"));
        assert!(!is_descriptive_or_range_dim("M-12"));
        assert!(!is_descriptive_or_range_dim("B-2"));
        assert!(!is_descriptive_or_range_dim("B-12"));
        assert!(!is_descriptive_or_range_dim("P+1"));
        assert!(!is_descriptive_or_range_dim("1500"));
        assert!(!is_descriptive_or_range_dim("1200mm"));
        assert!(!is_descriptive_or_range_dim("DN100"));
        // Real measurable dimensions alongside parenthesized detail/grid callouts
        assert!(!is_descriptive_or_range_dim("3600 (B/2)"));
        assert!(!is_descriptive_or_range_dim("2400 (A/3)"));
    }

    /// A drawing saved on its sheet tab (`$TILEMODE=0`): a sheet border on Layout1 plus,
    /// when given, one model LINE on `model_layer`, and the border on `border_layer`.
    fn tilemode0_sheet_doc(model_layer: Option<&str>, border_layer: &str) -> acadrust::CadDocument {
        use acadrust::entities::{Line, LwPolyline};
        use acadrust::types::Vector2;
        let mut doc = acadrust::CadDocument::new();
        doc.header.show_model_space = false;
        if let Some(layer) = model_layer {
            let mut line = Line::from_coords(0.0, 0.0, 0.0, 40.0, 0.0, 0.0);
            line.common.layer = layer.to_string();
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        let mut border = LwPolyline::from_points(vec![
            Vector2::new(0.0, 0.0),
            Vector2::new(841.0, 0.0),
            Vector2::new(841.0, 594.0),
            Vector2::new(0.0, 594.0),
        ]);
        border.close();
        border.common.layer = border_layer.to_string();
        doc.add_entity_to_layout(EntityType::LwPolyline(border), "Layout1").unwrap();
        doc
    }

    fn diff_tilemode0_pair(
        a: &acadrust::CadDocument,
        b: &acadrust::CadDocument,
        layout: &str,
    ) -> DiffOutcome {
        let dir = tempfile::tempdir().unwrap();
        let (pa, pb) = (dir.path().join("a.dxf"), dir.path().join("b.dxf"));
        acadrust::DxfWriter::new(a).write_to_file(&pa).unwrap();
        acadrust::DxfWriter::new(b).write_to_file(&pb).unwrap();
        diff_impl_opts(pa.to_str().unwrap(), pb.to_str().unwrap(), layout, false, None, None, None, false)
            .unwrap()
    }

    #[test]
    fn diff_auto_compares_model_space_of_a_drawing_saved_on_its_sheet() {
        let a = tilemode0_sheet_doc(Some("Deck"), "FRAME");
        let b = tilemode0_sheet_doc(Some("Stairs"), "FRAME");
        let out = diff_tilemode0_pair(&a, &b, "auto");
        assert_eq!(out.layout_selection_reason, "measure_defaults_to_model_space");
        assert!(crate::is_model_layout(&b, &out.target_layout), "{}", out.target_layout);
        assert_eq!(out.active_layout_per_tilemode.as_deref(), Some("Layout1"));
        assert_eq!((out.modified, out.total_changes), (1, 1), "{:?}", out.changes.iter().map(|c| &c.detail).collect::<Vec<_>>());
        assert_eq!(out.changes[0].detail, "layer: 'Deck' -> 'Stairs'");

        // An explicit sheet is still honoured: its only entity, the border, did not change.
        let sheet = diff_tilemode0_pair(&a, &b, "Layout1");
        assert_eq!(sheet.layout_selection_reason, "explicit_arg");
        assert_eq!(sheet.target_layout, "Layout1");
        assert!(sheet.total_a >= 1, "the border is compared");
        assert_eq!(sheet.total_changes, 0);
    }

    #[test]
    fn diff_auto_keeps_both_revisions_in_model_when_one_model_is_empty() {
        let drawn = tilemode0_sheet_doc(Some("Deck"), "FRAME");
        let erased = tilemode0_sheet_doc(None, "FRAME");
        let removed = diff_tilemode0_pair(&drawn, &erased, "auto");
        assert_eq!(removed.layout_selection_reason, "measure_defaults_to_model_space");
        assert_eq!((removed.removed, removed.added, removed.total_changes), (1, 0, 1));
        let added = diff_tilemode0_pair(&erased, &drawn, "auto");
        assert_eq!((added.removed, added.added, added.total_changes), (0, 1, 1));
        assert!(crate::is_model_layout(&erased, &added.layout), "{}", added.layout);
    }

    #[test]
    fn diff_auto_falls_back_to_the_sheet_when_both_models_are_empty() {
        let a = tilemode0_sheet_doc(None, "FRAME");
        let b = tilemode0_sheet_doc(None, "TITLE");
        let out = diff_tilemode0_pair(&a, &b, "auto");
        assert_eq!(out.layout_selection_reason, "measure_fallback_empty_model");
        assert_eq!(out.target_layout, "Layout1");
        assert_eq!((out.modified, out.total_changes), (1, 1));
    }

    #[test]
    fn diff_auto_on_a_model_tab_drawing_is_unchanged_by_scheme_a() {
        let mut a = tilemode0_sheet_doc(Some("Deck"), "FRAME");
        let mut b = tilemode0_sheet_doc(Some("Stairs"), "FRAME");
        a.header.show_model_space = true;
        b.header.show_model_space = true;
        let out = diff_tilemode0_pair(&a, &b, "auto");
        assert_eq!(out.layout_selection_reason, "measure_defaults_to_model_space");
        assert_eq!(out.active_layout_per_tilemode.as_deref(), Some(out.layout.as_str()));
        assert_eq!(out.modified, 1);
    }
}
