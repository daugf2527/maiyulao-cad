#![allow(unused_imports)]
use acadrust::entities::{AttachmentPoint, Entity, TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, DwgReader, DxfReader, EntityType, Handle};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::{
    advanced_tables, batch_frames, cad_protocol, cad_trace, ctb, curves, decode_ctx, domains,
    expander, fidelity_ext, format_units, hatch_table, health_annotate, mcp_stdio, pdf_export,
    protocol, render, rich_ir, scene_ir, shx_font, svg_labels, symbol_match, tiles, topology,
    transform, v7_bridge,
};

use crate::{
    build_layer_states, check_block_expand, detect_declared_unit_vote_from_texts,
    ensure_domain_hooks_registered, parse_dimpost_unit_to_m, BlockExpandGuard, DeclaredUnitVote,
    LayerState, BUILD_GIT_HEAD, BUILD_ID, BUILD_SRC_HASH, CORE_VERSION, MAX_BLOCK_DEPTH,
};
use crate::text_decode::*;
use crate::doc_loader::*;
use crate::geometry_core::*;
use crate::dimensions_scale::*;
use crate::inspect_engine::*;
use crate::titleblock_tables::*;

pub(crate) fn parse_explicit_unit_to_meters(unit: Option<&str>) -> Result<Option<f64>, String> {
    let Some(raw) = unit else {
        return Ok(None);
    };
    let u = raw.trim().to_ascii_lowercase();
    match u.as_str() {
        "" | "auto" => Ok(None),
        _ => cad_plugin_api::rule_pack::unit_conversion_for(&u, "explicit")
            .map(|factor| Some(factor.len_to_m))
            .ok_or_else(|| format!(
                "InvalidUnit: unsupported --unit '{}', expected auto|mm|cm|m|in|ft",
                raw
            )),
    }
}

pub fn stats_impl(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    layer_filter: Option<&str>,
    region_bbox: Option<(f64, f64, f64, f64)>,
) -> Result<StatsOutput, String> {
    stats_impl_with_measure_opts(path_str, layout_arg, auto_rotate, layer_filter, region_bbox, None, None)
}

pub fn stats_impl_with_measure_opts(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    layer_filter: Option<&str>,
    region_bbox: Option<(f64, f64, f64, f64)>,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
) -> Result<StatsOutput, String> {
    stats_impl_with_full_opts(
        path_str,
        layout_arg,
        auto_rotate,
        layer_filter,
        region_bbox,
        unit_arg,
        scale_arg,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn stats_impl_with_full_opts(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    layer_filter: Option<&str>,
    region_bbox: Option<(f64, f64, f64, f64)>,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
    include_nonplot_layers: bool,
) -> Result<StatsOutput, String> {
    stats_impl_with_gap_tol(
        path_str,
        layout_arg,
        auto_rotate,
        layer_filter,
        region_bbox,
        unit_arg,
        scale_arg,
        include_nonplot_layers,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn stats_impl_with_gap_tol(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    layer_filter: Option<&str>,
    region_bbox: Option<(f64, f64, f64, f64)>,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
) -> Result<StatsOutput, String> {
    stats_impl_with_all_opts(
        path_str,
        layout_arg,
        auto_rotate,
        layer_filter,
        region_bbox,
        unit_arg,
        scale_arg,
        include_nonplot_layers,
        gap_tol,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn stats_impl_with_all_opts(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    layer_filter: Option<&str>,
    region_bbox: Option<(f64, f64, f64, f64)>,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
    include_occluded: bool,
) -> Result<StatsOutput, String> {
    if let Some(gt) = gap_tol {
        if !gt.is_finite() || gt < 0.0 {
            return Err(format!("InvalidGapTol: --gap-tol must be finite and >= 0 (got {gt})"));
        }
    }
    let explicit_to_m = parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let cached = load_cad_doc_cached(path_str)?;
    let probe = cached.probe.clone();
    let (effective_layout, layout_selection_reason, active_layout_per_tilemode, unit_mismatch_warning) = {
        let doc = &cached.doc;
        let layer_states = build_layer_states(doc);
        let (eff_lay, reason, tm_lay) =
            resolve_measure_layout_with_reason(doc, layout_arg, &layer_states)?;
        let (_raw_layout, _br_h, ents, _layouts) =
            resolve_active_layout(doc, &eff_lay, &layer_states)?;
        let umw = if eff_lay.eq_ignore_ascii_case("Model") {
            detect_unit_mismatch_for_doc(doc, &ents)
        } else {
            None
        };
        (eff_lay, reason, tm_lay, umw)
    };
    let is_paperspace = !effective_layout.eq_ignore_ascii_case("Model");

    let scene = crate::scene_ir::load_or_build_scene_with_rotate(
        path_str,
        &effective_layout,
        auto_rotate,
    )?;
    let layers_vec: Vec<String> = layer_filter
        .map(|lf| {
            lf.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let layer_set: HashSet<String> = layers_vec.iter().map(|s| s.to_ascii_lowercase()).collect();
    let norm_region = region_bbox.map(|(x0, y0, x1, y1)| [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]);

    let ps_breakdown = if is_paperspace {
        Some(crate::scene_ir::compute_paperspace_measure_breakdown(
            &cached.doc,
            &effective_layout,
            &scene,
            &layers_vec,
            norm_region,
            include_nonplot_layers,
            unit_arg,
            scale_arg,
        )?)
    } else {
        None
    };
    let stats_xref_status = fidelity_ext::collect_xref_status_rs(&cached.doc, Path::new(path_str));
    drop(cached);

    let loop_summary = crate::scene_ir::compute_closed_loops_with_all_opts(
        &scene,
        &layers_vec,
        norm_region,
        gap_tol,
        include_nonplot_layers,
        include_occluded,
    );

    struct BlkAcc {
        count: usize,
        layers: HashSet<String>,
        dynamic_count: usize,
        sample_attribs: Vec<BTreeMap<String, String>>,
    }
    struct LyAcc {
        entity_count: usize,
        total_length: f64,
        closed_area: f64,
        types: BTreeMap<String, usize>,
    }

    let mut blk_map: HashMap<String, BlkAcc> = HashMap::new();
    let mut ly_map: HashMap<String, LyAcc> = HashMap::new();
    let mut vis_entities = 0usize;
    let mut total_inserts = 0usize;
    let mut total_length = 0.0_f64;
    let mut skipped_nonfinite_len = 0usize;

    let intersects_nb = |bb: [f64; 4]| -> bool {
        if let Some(nb) = norm_region {
            bb[2] >= nb[0] && bb[0] <= nb[2] && bb[3] >= nb[1] && bb[1] <= nb[3]
        } else {
            true
        }
    };

    for ent in &scene.entities {
        if !include_occluded && ent.occluded_by_wipeout {
            continue;
        }
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if !intersects_nb(ent.bbox) {
            continue;
        }
        vis_entities += 1;
        let raw_len = if !matches!(
            ent.etype.as_str(),
            "DIMENSION"
                | "LEADER"
                | "MLEADER"
                | "ACAD_TABLE"
                | "HATCH"
                | "SOLID"
                | "3DFACE"
                | "WIPEOUT"
                | "RAY"
                | "XLINE"
                | "TEXT"
                | "MTEXT"
                | "ATTRIB"
                | "ATTDEF"
                | "POINT"
                | "STITCHED_TOKEN"
        ) {
            norm_region.map_or(ent.length, |nb| crate::scene_ir::length_in_rect(ent, nb))
        } else {
            0.0
        };
        let elen = if raw_len.is_finite() && raw_len >= 0.0 && raw_len <= MAX_SAFE_COORD * 4.0 {
            raw_len
        } else {
            skipped_nonfinite_len += 1;
            0.0
        };
        total_length += elen;
        let lacc = ly_map.entry(ent.layer.clone()).or_insert_with(|| LyAcc {
            entity_count: 0,
            total_length: 0.0,
            closed_area: 0.0,
            types: BTreeMap::new(),
        });
        lacc.entity_count += 1;
        lacc.total_length += elen;
        *lacc.types.entry(ent.etype.clone()).or_insert(0) += 1;
    }

    for lacc in ly_map.values_mut() {
        let _ = lacc;
    }
    for (ly_name, acc) in &mut ly_map {
        if let Some(&net) = loop_summary.by_layer_net_area.get(&ly_name.to_ascii_lowercase()) {
            acc.closed_area = net;
        }
    }

    for bi in &scene.block_instances {
        if !layer_set.is_empty() && !layer_set.contains(&bi.layer.to_ascii_lowercase()) {
            continue;
        }
        if !intersects_nb(bi.bbox) {
            continue;
        }
        total_inserts += 1;
        let is_dyn = bi.is_dynamic_block
            || bi.block_name.starts_with("*U")
            || bi.raw_block_name.starts_with("*U");
        let bacc = blk_map.entry(bi.block_name.clone()).or_insert_with(|| BlkAcc {
            count: 0,
            layers: HashSet::new(),
            dynamic_count: 0,
            sample_attribs: Vec::new(),
        });
        bacc.count += 1;
        bacc.layers.insert(bi.layer.clone());
        if is_dyn {
            bacc.dynamic_count += 1;
        }
        if !bi.attribs.is_empty() && bacc.sample_attribs.len() < 5 {
            bacc.sample_attribs.push(bi.attribs.clone());
        }
    }

    let area_scale = s_mult * s_mult;
    let total_net_area_raw = loop_summary.total_net_area.map(|a| a * area_scale);
    let total_gross_area_raw = loop_summary.total_gross_area.map(|a| a * area_scale);
    let total_net_area_lb = loop_summary
        .total_net_area_lower_bound
        .map(|a| round_sig12(a * area_scale));
    let total_gross_area_lb = loop_summary
        .total_gross_area_lower_bound
        .map(|a| round_sig12(a * area_scale));
    let hatch_area_raw = loop_summary.hatch_area * area_scale;
    let total_net_area = total_net_area_raw.map(round_sig12);
    let total_gross_area = total_gross_area_raw.map(round_sig12);
    let hatch_area = round_sig12(hatch_area_raw);
    let local_dim_samples = scene.dim_samples_for_bbox(norm_region);
    let declared_unit_vote = detect_declared_unit_vote_from_texts(
        scene.entities.iter().filter_map(|e| e.text.as_deref()),
        norm_region.is_some(),
    );
    let (resolved_to_m, calibrated_scale, scale_source, mut area_m2_unavailable_reason, emit_unit_warn) =
        resolve_m_per_cad_with_vote(
            explicit_to_m,
            scale_arg,
            scene.units.insunits_code,
            scene.units.to_meters,
            unit_mismatch_warning.as_ref(),
            &declared_unit_vote,
            &local_dim_samples,
            None,
        );
    let total_net_area_m2 = match (total_net_area_raw, resolved_to_m) {
        (Some(net), Some(m)) => Some(round_sig12(net * m * m)),
        _ => None,
    };
    if total_net_area_raw.is_none() {
        area_m2_unavailable_reason = Some(crate::derive_area_m2_unavailable_reason(
            &loop_summary.degraded_reasons,
            area_m2_unavailable_reason,
        ));
    }
    let scale_zones: Vec<ScaleZoneRow> =
        if !is_paperspace && area_m2_unavailable_reason.as_deref() == Some("multi_scale_modelspace")
        {
            compute_scale_zones_for_loops(
                &local_dim_samples,
                &loop_summary.rows,
                scene.units.insunits_code,
                scene.units.to_meters,
                &declared_unit_vote,
                area_scale,
            )
        } else {
            Vec::new()
        };
    let header_insunits_area_m2 = if !is_paperspace
        && total_net_area_m2.is_none()
        && explicit_to_m.is_none()
        && scale_arg.is_none()
        && scene.units.insunits_code != 0
        && unit_mismatch_warning.is_none()
        && area_m2_unavailable_reason.as_deref() == Some("no_calibrating_dimensions")
    {
        match (total_net_area_raw, scene.units.to_meters) {
            (Some(net), Some(hm)) => Some(round_sig12(net * hm * hm)),
            _ => None,
        }
    } else {
        None
    };
    let area_m2_confidence =
        crate::area_m2_confidence_label(total_net_area_m2, header_insunits_area_m2);
    let total_net_area_m2_declared = if emit_unit_warn {
        match (total_net_area_raw, unit_mismatch_warning.as_ref()) {
            (Some(net), Some(w)) => Some(round_sig12(net * w.suggested_area_scale_to_m2)),
            _ => None,
        }
    } else {
        None
    };
    let unit_mismatch_warning = if emit_unit_warn {
        unit_mismatch_warning
    } else {
        None
    };
    let mut by_block: Vec<BlockStatRow> = blk_map
        .into_iter()
        .map(|(block, acc)| {
            let mut layers: Vec<String> = acc.layers.into_iter().collect();
            layers.sort();
            let canonical_block = if acc.dynamic_count > 0 && !block.starts_with("*U") {
                Some(block.clone())
            } else {
                None
            };
            BlockStatRow {
                block,
                canonical_block,
                count: acc.count,
                layers,
                dynamic_count: acc.dynamic_count,
                sample_attribs: acc.sample_attribs,
            }
        })
        .collect();
    by_block.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.block.cmp(&b.block)));

    let area_certainty_layer = loop_summary.area_certainty;
    let layer_areas_reliable = loop_summary.total_net_area.is_some();
    let mut by_layer: Vec<LayerStatRow> = ly_map
        .into_iter()
        .map(|(layer, acc)| LayerStatRow {
            layer,
            entity_count: acc.entity_count,
            total_length: round_sig12(acc.total_length * s_mult),
            closed_area: layer_areas_reliable.then(|| round_sig12(acc.closed_area * area_scale)),
            area_certainty: area_certainty_layer,
            types: acc.types,
        })
        .collect();
    by_layer.sort_by(|a, b| {
        b.entity_count
            .cmp(&a.entity_count)
            .then_with(|| a.layer.cmp(&b.layer))
    });

    let (
        out_linear_length,
        mut out_closed_area,
        mut out_net_area,
        mut out_gross_area,
        mut out_net_area_lb,
        mut out_gross_area_lb,
        out_hatch_area,
        mut out_loops_incomplete,
        mut out_degraded,
        mut out_degraded_reasons,
        mut out_area_certainty,
        out_excluded_nonplot,
        mut out_net_area_m2,
        mut out_net_area_m2_declared,
        out_calibrated_scale,
        out_scale_source,
        mut out_m2_reason,
        out_paper,
        out_viewports,
        out_model_visible_union,
    ) = if let Some(bd) = ps_breakdown {
        (
            bd.paper.total_linear_length,
            bd.paper.total_net_area,
            bd.paper.total_net_area,
            bd.paper.total_gross_area,
            None,
            None,
            bd.paper.hatch_area,
            bd.paper_loops_incomplete,
            bd.paper_degraded,
            bd.paper_degraded_reasons,
            bd.combined_area_certainty,
            bd.paper_excluded_nonplot_layers,
            None,
            None,
            None,
            "plot_settings".to_string(),
            Some("paperspace_sheet_units_not_building_m2".to_string()),
            Some(bd.paper),
            Some(bd.viewports),
            Some(bd.model_visible_union),
        )
    } else {
        (
            round_sig12(total_length * s_mult),
            total_net_area,
            total_net_area,
            total_gross_area,
            total_net_area_lb,
            total_gross_area_lb,
            hatch_area,
            loop_summary.loops_incomplete,
            loop_summary.degraded,
            loop_summary.degraded_reasons,
            loop_summary.area_certainty,
            loop_summary.excluded_nonplot_layers,
            total_net_area_m2,
            total_net_area_m2_declared,
            calibrated_scale,
            scale_source,
            area_m2_unavailable_reason,
            None,
            None,
            None,
        )
    };
    let mut out_header_insunits_area_m2 = if is_paperspace {
        None
    } else {
        header_insunits_area_m2
    };
    let mut out_area_m2_confidence = if is_paperspace {
        "unavailable".to_string()
    } else {
        area_m2_confidence
    };
    let mut out_scale_zones = if is_paperspace {
        Vec::new()
    } else {
        scale_zones
    };

    crate::append_scene_doc_degraded_reasons(
        &mut out_degraded_reasons,
        &probe,
        &stats_xref_status,
        &scene.missing_xref_blocks,
    );
    if !out_degraded_reasons.is_empty() {
        out_degraded = true;
    }
    if crate::has_doc_completeness_degradation(&out_degraded_reasons) {
        if let Some(g) = out_gross_area.take() {
            out_gross_area_lb = Some(g);
        }
        out_net_area = None;
        out_closed_area = None;
        out_net_area_lb = None;
        out_loops_incomplete = true;
        let doc_cap = if by_layer.is_empty() {
            crate::scene_ir::AreaCertainty::Unavailable
        } else {
            crate::scene_ir::AreaCertainty::Partial
        };
        out_area_certainty = out_area_certainty.combine(doc_cap);
    }
    // Single invariant: whenever net area is unavailable/degraded, clear ALL derived area
    // fields so no stale m2/header/scale-zone/per-layer area can leak to downstream consumers.
    if out_net_area.is_none() {
        out_closed_area = None;
        out_net_area_m2 = None;
        out_net_area_m2_declared = None;
        out_header_insunits_area_m2 = None;
        out_area_m2_confidence = "unavailable".to_string();
        out_scale_zones.clear();
        if !is_paperspace {
            out_m2_reason = Some(crate::derive_area_m2_unavailable_reason(
                &out_degraded_reasons,
                out_m2_reason,
            ));
        }
        for row in &mut by_layer {
            row.closed_area = None;
            row.area_certainty = out_area_certainty;
        }
    } else {
        for row in &mut by_layer {
            row.area_certainty = out_area_certainty;
        }
    }

    Ok(StatsOutput {
        ok: true,
        probe,
        active_layout: scene.active_layout.clone(),
        layout_selection_reason,
        active_layout_per_tilemode,
        units_source: scene.units.units_source.clone(),
        units: scene.units.clone(),
        ucs_deg: scene.ucs_deg,
        total_visible_entities: vis_entities,
        total_inserts,
        total_linear_length: out_linear_length,
        total_closed_area: out_closed_area,
        total_net_area: out_net_area,
        total_gross_area: out_gross_area,
        total_net_area_lower_bound: out_net_area_lb,
        total_gross_area_lower_bound: out_gross_area_lb,
        hatch_area: out_hatch_area,
        loops_incomplete: out_loops_incomplete,
        degraded: out_degraded,
        degraded_reasons: out_degraded_reasons,
        area_certainty: out_area_certainty,
        excluded_nonplot_layers: out_excluded_nonplot,
        total_net_area_m2: out_net_area_m2,
        header_insunits_area_m2: out_header_insunits_area_m2,
        area_m2_confidence: out_area_m2_confidence,
        scale_zones: out_scale_zones,
        total_net_area_m2_declared: out_net_area_m2_declared,
        calibrated_scale: out_calibrated_scale,
        scale_source: out_scale_source,
        area_m2_unavailable_reason: out_m2_reason,
        by_block,
        by_layer,
        unit_mismatch_warning,
        depth_truncated_count: scene.depth_truncated_count,
        cycle_refs_count: scene.cycle_refs_count,
        invalid_entities_skipped: scene.invalid_entities_skipped + skipped_nonfinite_len,
        measure_unit: unit_arg.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()),
        measure_scale: scale_arg,
        paper: out_paper,
        viewports: out_viewports,
        model_visible_union: out_model_visible_union,
        gap_tol_applied: loop_summary.gap_tol_applied,
        gap_snapped_count: loop_summary.gap_tol_applied.map(|_| loop_summary.gap_snapped_count),
    })
}

#[derive(Serialize, Clone, Debug)]
pub struct SearchHit {
    pub source: &'static str,
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub suggested_bbox: [f64; 4],
}

#[derive(Serialize, Clone, Debug)]
pub struct SearchEntityItem {
    pub etype: &'static str,
    pub source: &'static str,
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub bbox: [f64; 4],
    pub suggested_bbox: [f64; 4],
}

#[derive(Serialize, Clone, Debug)]
pub struct SearchOutput {
    pub ok: bool,
    pub query: String,
    pub active_layout: String,
    pub hit_count: usize,
    pub returned_hits: usize,
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    pub hits: Vec<SearchHit>,
    /// Canonical `entities` array invariant across all `query` filter combinations (`V6-19`).
    pub entities: Vec<SearchEntityItem>,
}

#[inline]
pub(crate) fn canonical_entity_type(raw: &str) -> &str {
    match raw {
        "dim" => "dimension",
        "mleader" => "multileader",
        "native_table" => "acad_table",
        other => other,
    }
}

pub(crate) fn entity_matches_type_filter(actual_etype: &str, allowed_types: &HashSet<String>) -> bool {
    entity_matches_type_filter_with_text(actual_etype, Some("_"), allowed_types)
}

pub(crate) fn entity_matches_type_filter_with_text(
    actual_etype: &str,
    text: Option<&str>,
    allowed_types: &HashSet<String>,
) -> bool {
    if allowed_types.is_empty() {
        return true;
    }
    let actual = actual_etype.trim().to_ascii_lowercase();
    let canonical = canonical_entity_type(&actual);
    if allowed_types.contains("any_text")
        && matches!(
            canonical,
            "text"
                | "mtext"
                | "attrib"
                | "tolerance"
                | "multileader"
                | "acad_table_cell"
                | "acad_table_field"
                | "acad_proxy_text"
                | "vertical_label"
                | "callout_cluster"
                | "design_note"
        )
    {
        if matches!(canonical, "multileader" | "tolerance" | "acad_proxy_text")
            && !text.is_some_and(|s| !s.trim().is_empty())
        {
            return false;
        }
        return true;
    }
    allowed_types.iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        let want = canonical_entity_type(&low);
        want == canonical || want == actual
    })
}

/// Search an inspected CAD document across texts, vertical labels, dimensions,
/// native tables, grid tables, and design notes, supporting optional spatial/layer/type filters and pagination.
#[allow(clippy::too_many_arguments)]
pub fn search_inspect_output_filtered_paged(
    res: &InspectOutput,
    pattern: &str,
    is_regex: bool,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    types: &[String],
    offset: usize,
    limit: usize,
) -> Result<SearchOutput, String> {
    let norm_bbox = bbox.map(|b| [b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3])]);
    let layer_set: HashSet<String> = layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let type_set: HashSet<String> = types
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let span = res
        .bbox
        .as_ref()
        .map(|b| (b.width.max(b.height) * 0.08).max(1e-4))
        .unwrap_or(500.0);
    let re = if is_regex {
        if pattern.len() > 2048 {
            return Err("Regex pattern exceeds maximum length of 2048 bytes".to_string());
        }
        Some(
            regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(2 * 1024 * 1024)
                .dfa_size_limit(2 * 1024 * 1024)
                .build()
                .map_err(|e| format!("Invalid regex: {e}"))?,
        )
    } else {
        None
    };
    let needle_l = pattern.to_lowercase();
    let matches = |s: &str| -> bool {
        if let Some(ref r) = re {
            r.is_match(s)
        } else {
            s.to_lowercase().contains(&needle_l)
        }
    };
    let in_filter_box = |actual_bb: [f64; 4]| -> bool {
        let Some(nb) = norm_bbox else {
            return true;
        };
        let eps = 1e-4;
        actual_bb[2] >= nb[0] - eps
            && actual_bb[0] <= nb[2] + eps
            && actual_bb[3] >= nb[1] - eps
            && actual_bb[1] <= nb[3] + eps
    };
    let passes_filters = |actual_etype: &str, layer: &str, actual_bb: [f64; 4]| -> bool {
        if !in_filter_box(actual_bb) {
            return false;
        }
        if !layer_set.is_empty() && !layer_set.contains(&layer.trim().to_ascii_lowercase()) {
            return false;
        }
        if !type_set.is_empty() && !entity_matches_type_filter(actual_etype, &type_set) {
            return false;
        }
        true
    };
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut hits = Vec::new();

    for t in &res.texts {
        if matches(&t.text) && passes_filters(&t.etype, &t.layer, [t.x, t.y, t.x, t.y]) {
            hits.push(SearchHit {
                source: "TEXT",
                text: t.text.clone(),
                x: r2(t.x),
                y: r2(t.y),
                layer: t.layer.clone(),
                handle: t.handle.clone(),
                suggested_bbox: [
                    r2(t.x - span),
                    r2(t.y - span),
                    r2(t.x + span),
                    r2(t.y + span),
                ],
            });
        }
    }
    for vl in &res.vertical_labels {
        if matches(&vl.text) && passes_filters("VERTICAL_LABEL", &vl.layer, [vl.x, vl.y, vl.x, vl.y]) {
            hits.push(SearchHit {
                source: "VERTICAL_LABEL",
                text: vl.text.clone(),
                x: r2(vl.x),
                y: r2(vl.y),
                layer: vl.layer.clone(),
                handle: None,
                suggested_bbox: [
                    r2(vl.x - span),
                    r2(vl.y - span),
                    r2(vl.x + span),
                    r2(vl.y + span),
                ],
            });
        }
    }
    for cc in &res.callout_clusters {
        let cc_layer = cc.layers.first().map(String::as_str).unwrap_or("");
        let layer_ok = if layer_set.is_empty() {
            true
        } else {
            cc.layers
                .iter()
                .any(|ly| layer_set.contains(&ly.trim().to_ascii_lowercase()))
        };
        if matches(&cc.text)
            && layer_ok
            && in_filter_box(cc.bbox)
            && entity_matches_type_filter("CALLOUT_CLUSTER", &type_set)
        {
            hits.push(SearchHit {
                source: "CALLOUT_CLUSTER",
                text: cc.text.clone(),
                x: r2(cc.x),
                y: r2(cc.y),
                layer: cc_layer.to_string(),
                handle: cc.handles.first().cloned(),
                suggested_bbox: [
                    r2(cc.bbox[0] - span),
                    r2(cc.bbox[1] - span),
                    r2(cc.bbox[2] + span),
                    r2(cc.bbox[3] + span),
                ],
            });
        }
    }
    for d in &res.dims {
        if matches(&d.shown) && passes_filters("DIMENSION", &d.layer, [d.x, d.y, d.x, d.y]) {
            hits.push(SearchHit {
                source: "DIM",
                text: d.shown.clone(),
                x: r2(d.x),
                y: r2(d.y),
                layer: d.layer.clone(),
                handle: d.handle.clone(),
                suggested_bbox: [
                    r2(d.x - span),
                    r2(d.y - span),
                    r2(d.x + span),
                    r2(d.y + span),
                ],
            });
        }
    }
    for tbl in &res.native_tables {
        if !passes_filters("ACAD_TABLE", &tbl.layer, tbl.bbox) {
            continue;
        }
        let title = tbl.table_title.as_deref().unwrap_or("");
        let cx = (tbl.bbox[0] + tbl.bbox[2]) * 0.5;
        let cy = (tbl.bbox[1] + tbl.bbox[3]) * 0.5;
        let sb = [
            r2(tbl.bbox[0]),
            r2(tbl.bbox[1]),
            r2(tbl.bbox[2]),
            r2(tbl.bbox[3]),
        ];
        if !title.is_empty() && matches(title) && !tbl.rows.iter().any(|r| r == title && matches(r)) {
            hits.push(SearchHit {
                source: "NATIVE_TABLE",
                text: title.chars().take(160).collect(),
                x: r2(cx),
                y: r2(cy),
                layer: tbl.layer.clone(),
                handle: tbl.handle.clone(),
                suggested_bbox: sb,
            });
        }
        for row in &tbl.rows {
            if matches(row) {
                hits.push(SearchHit {
                    source: "NATIVE_TABLE",
                    text: row.chars().take(160).collect(),
                    x: r2(cx),
                    y: r2(cy),
                    layer: tbl.layer.clone(),
                    handle: tbl.handle.clone(),
                    suggested_bbox: sb,
                });
            }
        }
    }
    for tbl in &res.grid_tables {
        if !passes_filters("GRID_TABLE", "", tbl.bbox) {
            continue;
        }
        let title = tbl.table_title.as_deref().unwrap_or("");
        let cx = (tbl.bbox[0] + tbl.bbox[2]) * 0.5;
        let cy = (tbl.bbox[1] + tbl.bbox[3]) * 0.5;
        let sb = [
            r2(tbl.bbox[0]),
            r2(tbl.bbox[1]),
            r2(tbl.bbox[2]),
            r2(tbl.bbox[3]),
        ];
        if !title.is_empty() && matches(title) && !tbl.rows.iter().any(|r| r == title && matches(r)) {
            hits.push(SearchHit {
                source: "GRID_TABLE",
                text: title.chars().take(160).collect(),
                x: r2(cx),
                y: r2(cy),
                layer: String::new(),
                handle: tbl.handle.clone(),
                suggested_bbox: sb,
            });
        }
        for row in &tbl.rows {
            if matches(row) {
                hits.push(SearchHit {
                    source: "GRID_TABLE",
                    text: row.chars().take(160).collect(),
                    x: r2(cx),
                    y: r2(cy),
                    layer: String::new(),
                    handle: tbl.handle.clone(),
                    suggested_bbox: sb,
                });
            }
        }
    }
    for note in &res.design_notes {
        if !passes_filters("DESIGN_NOTE", "", note.bbox) {
            continue;
        }
        let cx = (note.bbox[0] + note.bbox[2]) * 0.5;
        let cy = (note.bbox[1] + note.bbox[3]) * 0.5;
        let sb = [
            r2(note.bbox[0]),
            r2(note.bbox[1]),
            r2(note.bbox[2]),
            r2(note.bbox[3]),
        ];
        if matches(&note.header) && !note.lines.iter().any(|l| l == &note.header && matches(l)) {
            hits.push(SearchHit {
                source: "DESIGN_NOTE",
                text: note.header.chars().take(160).collect(),
                x: r2(cx),
                y: r2(cy),
                layer: String::new(),
                handle: None,
                suggested_bbox: sb,
            });
        }
        for line in &note.lines {
            if matches(line) {
                hits.push(SearchHit {
                    source: "DESIGN_NOTE",
                    text: line.chars().take(160).collect(),
                    x: r2(cx),
                    y: r2(cy),
                    layer: String::new(),
                    handle: None,
                    suggested_bbox: sb,
                });
            }
        }
    }

    let hit_count = hits.len();
    let slice_start = offset.min(hit_count);
    let cap = if limit == 0 {
        hit_count - slice_start
    } else {
        limit.max(1)
    };
    let paged_hits: Vec<SearchHit> = hits.into_iter().skip(slice_start).take(cap).collect();
    let returned_hits = paged_hits.len();
    let truncated = slice_start + returned_hits < hit_count;
    let next_offset = if truncated {
        Some(slice_start + returned_hits)
    } else {
        None
    };
    let entities: Vec<SearchEntityItem> = paged_hits
        .iter()
        .map(|h| SearchEntityItem {
            etype: h.source,
            source: h.source,
            layer: h.layer.clone(),
            handle: h.handle.clone(),
            text: h.text.clone(),
            x: h.x,
            y: h.y,
            bbox: [h.x, h.y, h.x, h.y],
            suggested_bbox: h.suggested_bbox,
        })
        .collect();
    Ok(SearchOutput {
        ok: true,
        query: pattern.to_string(),
        active_layout: res.active_layout.clone(),
        hit_count,
        returned_hits,
        total: hit_count,
        offset: slice_start,
        returned: returned_hits,
        truncated,
        next_offset,
        hits: paged_hits,
        entities,
    })
}

pub fn search_inspect_output_paged(
    res: &InspectOutput,
    pattern: &str,
    is_regex: bool,
    offset: usize,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_inspect_output_filtered_paged(res, pattern, is_regex, None, &[], &[], offset, limit)
}

pub fn search_inspect_output(
    res: &InspectOutput,
    pattern: &str,
    is_regex: bool,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_inspect_output_paged(res, pattern, is_regex, 0, limit)
}

#[allow(clippy::too_many_arguments)]
pub fn search_file_rs_filtered_paged(
    path: &str,
    pattern: &str,
    is_regex: bool,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    types: &[String],
    offset: usize,
    limit: usize,
) -> Result<SearchOutput, String> {
    let res = inspect_impl(path, layout, auto_rotate)?;
    search_inspect_output_filtered_paged(&res, pattern, is_regex, bbox, layers, types, offset, limit)
}

pub fn search_file_rs_paged(
    path: &str,
    pattern: &str,
    is_regex: bool,
    layout: &str,
    auto_rotate: bool,
    offset: usize,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_file_rs_filtered_paged(path, pattern, is_regex, layout, auto_rotate, None, &[], &[], offset, limit)
}

pub fn search_file_rs(
    path: &str,
    pattern: &str,
    is_regex: bool,
    layout: &str,
    auto_rotate: bool,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_file_rs_paged(path, pattern, is_regex, layout, auto_rotate, 0, limit)
}

