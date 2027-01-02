use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::dimensions_scale::{
    detect_unit_mismatch_from_texts, round_sig12, BlockStatRow,
    InspectOutput, LayerStatRow, StatsOutput,
};
use crate::geometry_core::resolve_measure_layout_with_reason;
use crate::inspect_engine::inspect_impl;
use crate::{build_layer_states, detect_declared_unit_vote_from_texts, scene_ir};

pub(crate) use cad_kernel::format_units::parse_explicit_unit_to_meters;

/// Structured options bundle for [`stats_impl_with_opts`].
#[derive(Debug, Clone, Copy)]
pub struct MeasureStatsOpts<'a> {
    pub auto_rotate: bool,
    pub layer_filter: Option<&'a str>,
    pub region_bbox: Option<(f64, f64, f64, f64)>,
    pub unit_arg: Option<&'a str>,
    pub scale_arg: Option<f64>,
    pub include_nonplot_layers: bool,
    pub gap_tol: Option<f64>,
    pub include_occluded: bool,
    pub skip_closed_loops: bool,
}

impl Default for MeasureStatsOpts<'_> {
    fn default() -> Self {
        Self {
            auto_rotate: true,
            layer_filter: None,
            region_bbox: None,
            unit_arg: None,
            scale_arg: None,
            include_nonplot_layers: false,
            gap_tol: None,
            include_occluded: false,
            skip_closed_loops: false,
        }
    }
}

/// Structured options bundle for [`measure_only_typed`].
#[derive(Debug, Clone, Copy)]
pub struct MeasureOnlyOpts<'a> {
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub unit: Option<&'a str>,
    pub scale: Option<f64>,
    pub include_nonplot_layers: bool,
    pub include_occluded: bool,
    pub only: &'a str,
}

/// Per-layer linear length row emitted by `measure --only lengths`.
#[derive(Debug, Clone, Serialize)]
pub struct MeasureOnlyLayerLengthRow {
    pub layer: String,
    pub entity_count: usize,
    pub total_length: f64,
    pub types: BTreeMap<String, usize>,
}

/// Narrow projection payload for [`MeasureOnlyOutput`].
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "only", rename_all = "lowercase")]
pub enum MeasureOnlyDetail {
    #[serde(rename = "layer-areas")]
    LayerAreas {
        by_layer: Vec<LayerStatRow>,
        measure_scale: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        measure_unit: Option<String>,
    },
    Blocks {
        total_inserts: usize,
        by_block: Vec<BlockStatRow>,
    },
    Lengths {
        total_visible_entities: usize,
        total_linear_length: f64,
        length_basis: scene_ir::length::LengthBasisReport,
        by_layer: Vec<MeasureOnlyLayerLengthRow>,
        #[serde(skip_serializing_if = "Option::is_none")]
        xclip: Option<scene_ir::source::ModelClipLengthReport>,
        meters_per_scaled_unit: Option<f64>,
        scale_source: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        length_unit_unavailable_reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        measure_scale: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        measure_unit: Option<String>,
    },
}

/// Strongly-typed output for narrow `measure --only` projections.
#[derive(Debug, Clone, Serialize)]
pub struct MeasureOnlyOutput {
    pub ok: bool,
    pub active_layout: String,
    pub layout_selection_reason: String,
    pub units: scene_ir::DrawingUnits,
    pub units_source: String,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unresolved_block_names: Vec<String>,
    pub invalid_entities_skipped: usize,
    #[serde(flatten)]
    pub detail: MeasureOnlyDetail,
}

/// Metres per CAD unit a measure resolved from *drawing evidence*, given the
/// `meters_per_scaled_unit` / `scale_source` pair every measure projection reports.
///
/// Drawing evidence is the header unit or a `DIMLFAC` corroborated by a unit note, an area
/// label or a graphic scale bar. A manual `--unit`/`--scale` override (`explicit_override`)
/// is the caller's guess, and an uncalibrated sheet (or PaperSpace, which reports no scale)
/// has none, so neither answers the `base_unit` question (#1312/#1320).
pub fn drawing_calibrated_m_per_unit(
    meters_per_scaled_unit: Option<f64>,
    scale_source: &str,
) -> Option<f64> {
    meters_per_scaled_unit
        .filter(|m| m.is_finite() && *m > 0.0)
        .filter(|_| scale_source != "explicit_override")
}

impl MeasureOnlyOutput {
    /// Metres per CAD unit this projection calibrated from drawing evidence, if any. Only
    /// `--only lengths` resolves a scale; `blocks` / `layer-areas` resolve none.
    pub fn calibrated_m_per_unit(&self) -> Option<f64> {
        let MeasureOnlyDetail::Lengths { meters_per_scaled_unit, scale_source, .. } = &self.detail
        else {
            return None;
        };
        drawing_calibrated_m_per_unit(*meters_per_scaled_unit, scale_source)
    }
}

impl StatsOutput {
    /// Metres per CAD unit the default `measure` calibrated from drawing evidence, if any
    /// (see [`drawing_calibrated_m_per_unit`]).
    pub fn calibrated_m_per_unit(&self) -> Option<f64> {
        drawing_calibrated_m_per_unit(self.meters_per_scaled_unit, &self.scale_source)
    }
}

pub fn stats_impl(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    layer_filter: Option<&str>,
    region_bbox: Option<(f64, f64, f64, f64)>,
) -> Result<StatsOutput, String> {
    stats_impl_with_opts(
        path_str,
        layout_arg,
        &MeasureStatsOpts {
            auto_rotate,
            layer_filter,
            region_bbox,
            ..MeasureStatsOpts::default()
        },
    )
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
    stats_impl_with_opts(
        path_str,
        layout_arg,
        &MeasureStatsOpts {
            auto_rotate,
            layer_filter,
            region_bbox,
            unit_arg,
            scale_arg,
            ..MeasureStatsOpts::default()
        },
    )
}

struct LyAcc {
    entity_count: usize,
    total_length: f64,
    types: BTreeMap<String, usize>,
}

#[derive(Default)]
struct BlkAcc<'a> {
    canonical_block: Option<&'a str>,
    count: usize,
    layers: HashSet<String>,
    dynamic_count: usize,
    sample_attribs: Vec<BTreeMap<String, String>>,
}

struct Quantities<'a> {
    breakdown: scene_ir::length::Breakdown,
    by_block: Vec<BlockStatRow>,
    layers: HashMap<String, LyAcc>,
    vis_entities: usize,
    total_inserts: usize,
    total_length: f64,
    skipped_nonfinite_len: usize,
    xclip: Option<scene_ir::source::ModelClipTotals<'a>>,
}

struct QuantityScope<'a> {
    effective_layout: &'a str,
    layer_set: &'a HashSet<String>,
    norm_region: Option<[f64; 4]>,
    include_nonplot_layers: bool,
    include_occluded: bool,
}

/// Inclusive AABB overlap against an already normalized region.
fn bbox_touches(bb: [f64; 4], nb: [f64; 4]) -> bool {
    bb[2] >= nb[0] && bb[0] <= nb[2] && bb[3] >= nb[1] && bb[1] <= nb[3]
}

/// The INSERT placements `total_inserts`/`by_block` count: own-sheet placements on a paper
/// layout, the selected layers, and the region. `dynamic_bom_variants` reuses it so both
/// report one scope (nested and MINSERT placements included).
fn counted_block_instances<'s: 'f, 'f>(
    scene: &'s scene_ir::NormalizedScene,
    effective_layout: &'f str,
    layer_set: &'f HashSet<String>,
    region: Option<[f64; 4]>,
) -> impl Iterator<Item = &'s scene_ir::BlockInstanceRow> + 'f {
    let is_paperspace = !scene.is_model_space;
    scene.block_instances.iter().filter(move |bi| {
        (!is_paperspace || bi.space.eq_ignore_ascii_case(effective_layout))
            && (layer_set.is_empty() || layer_set.contains(&bi.layer.to_ascii_lowercase()))
            && region.is_none_or(|nb| bbox_touches(bi.bbox, nb))
    })
}

/// Which INSERT placements one `measure` layout response counts.
#[derive(Debug, Clone, Copy)]
pub struct MeasureInsertScope<'a> {
    /// The response's resolved `active_layout`.
    pub layout: &'a str,
    pub layers: &'a [String],
    pub bbox: Option<(f64, f64, f64, f64)>,
    /// `--instances` pages select placements with the page's own block/layer/region filter.
    pub instances: bool,
    pub block: Option<&'a str>,
}

/// Visit every placement one `measure` layout response counts (`by_block` for
/// stats/loops/`--only blocks`, the instance rows for `--instances`), external-reference rows
/// included, on the scene the response was measured from.
///
/// Returns why the scene left some host placements unexpanded (unresolved blocks, block depth or
/// cycle limits, MINSERT cap, entity budget), so the visited set is a lower bound; empty
/// otherwise. Geometry, XREF and document reasons never drop a placement and are not returned.
pub fn visit_measure_placements<'s>(
    scene: &'s scene_ir::NormalizedScene,
    scope: &MeasureInsertScope<'_>,
    mut observe: impl FnMut(&'s scene_ir::BlockInstanceRow),
) -> Result<Vec<String>, crate::CadError> {
    if scope.instances {
        // The instance pager's own predicates; its observer sees every match, page or not.
        scene_ir::block_instance_page(
            scene,
            scope.block,
            scope.bbox.map(Into::into),
            scope.layers,
            scene_ir::PageCursor::new(usize::MAX, 0),
            &mut observe,
            |_| (),
        );
    } else {
        let region = scope
            .bbox
            .map(crate::error_classify::validate_region_bbox)
            .transpose()?;
        let layer_set: HashSet<String> = scope
            .layers
            .iter()
            .flat_map(|s| s.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        counted_block_instances(scene, scope.layout, &layer_set, region).for_each(observe);
    }
    // An unresolved block reference drops its placements without setting `truncated`.
    Ok(scene.placement_expansion_reasons())
}

fn trace_contribution(
    scene: &scene_ir::NormalizedScene,
    ent: &scene_ir::SceneEntity,
    contribution: scene_ir::length::LengthContribution,
) {
    let Some(version) = scene.doc_id() else { return };
    let source = scene_ir::source::key(version, scene, ent);
    crate::cad_trace::emit_entity("measure.contribution", &source, serde_json::json!({
        "handle":ent.handle_hex, "kind":ent.etype, "source_document_id":ent.source_document_id,
        "insert_handle_path":ent.insert_handle_path, "pdf_origin":ent.pdf_origin,
        "length_before_xclip":contribution.length, "reason":contribution.reason,
    }));
}

fn collect_quantities<'a>(
    scene: &'a scene_ir::NormalizedScene,
    scope: &QuantityScope<'_>,
    ps_breakdown: Option<&scene_ir::PaperSpaceMeasureBreakdown>,
    only: Option<&str>,
) -> Result<Quantities<'a>, String> {
    let QuantityScope {
        effective_layout,
        layer_set,
        norm_region,
        include_nonplot_layers,
        include_occluded,
    } = *scope;
    let is_paperspace = !scene.is_model_space;
    let mut blk_map: HashMap<&str, BlkAcc<'_>> = HashMap::new();
    let mut ly_map: HashMap<String, LyAcc> = HashMap::new();
    let mut vis_entities = 0usize;
    let mut total_inserts = 0usize;
    let mut total_length = 0.0_f64;
    let mut skipped_nonfinite_len = 0usize;
    let mut breakdown = scene_ir::length::Breakdown::default();

    let intersects_nb = |bb: [f64; 4]| norm_region.is_none_or(|nb| bbox_touches(bb, nb));

    let length_policy = scene_ir::length::LengthPolicy {
        include_nonplot: include_nonplot_layers,
        explicit_layer: !layer_set.is_empty(),
        include_occluded,
        bounds: norm_region,
    };
    let mut xclip = scene_ir::source::ModelClipTotals::new(scene, length_policy);
    let entities = if only == Some("blocks") { &[][..] } else { &scene.entities[..] };
    let tracing = crate::cad_trace::is_enabled() && crate::cad_trace::is_recording_flow();
    for ent in entities {
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if !intersects_nb(ent.bbox) {
            continue;
        }
        let elen = if is_paperspace {
            if let Some(ps) = ps_breakdown {
                if ent.etype == "VIEWPORT" || ps.paper_clip_handles.contains(&ent.handle) {
                    continue;
                }
                if !ent.space.eq_ignore_ascii_case(effective_layout) {
                    // Keep a zero-valued row for viewport-only layouts for API compatibility.
                    if ps.paper_layer_lengths.is_empty() && ps.paper_rows.is_empty() {
                        ly_map.entry(ent.layer.clone()).or_insert_with(|| LyAcc {
                            entity_count: 0, total_length: 0., types: BTreeMap::new(),
                        });
                    }
                    continue;
                }
            }
            // Only native paper lengths from the breakdown may enter the layer totals.
            if !include_occluded && ent.occluded_by_wipeout {
                continue;
            }
            0.0
        } else {
            let contribution = length_policy.contribution(&scene.layers, ent);
            if tracing {
                trace_contribution(scene, ent, contribution);
            }
            breakdown.add(contribution);
            if let Some(totals) = &mut xclip {
                totals.add(ent, contribution)?;
            }
            match contribution.reason {
                scene_ir::length::LengthReason::Occluded => continue,
                scene_ir::length::LengthReason::InvalidLength => skipped_nonfinite_len += 1,
                _ => {}
            }
            contribution.length
        };
        vis_entities += 1;
        total_length += elen;
        let lacc = ly_map.entry(ent.layer.clone()).or_insert_with(|| LyAcc {
            entity_count: 0,
            total_length: 0.0,
            types: BTreeMap::new(),
        });
        lacc.entity_count += 1;
        lacc.total_length += elen;
        *lacc.types.entry(ent.etype.clone()).or_insert(0) += 1;
    }

    if let Some(bd) = ps_breakdown {
        for (ly_name, acc) in &mut ly_map {
            acc.total_length = bd.paper_layer_lengths.get(ly_name).copied().unwrap_or_default();
        }
    }

    let count_blocks = only.is_none_or(only_counts_blocks);
    let instances = counted_block_instances(scene, effective_layout, layer_set, norm_region);
    for bi in instances.filter(|_| count_blocks) {
        total_inserts += 1;
        let canonical = bi.canonical_block.as_deref();
        let bacc = blk_map.entry(canonical.unwrap_or(&bi.block_name)).or_default();
        bacc.canonical_block = canonical.or(bacc.canonical_block);
        bacc.count += 1;
        bacc.layers.insert(bi.layer.clone());
        bacc.dynamic_count += usize::from(bi.is_dynamic_block);
        if !bi.attribs.is_empty() && bacc.sample_attribs.len() < 5 {
            bacc.sample_attribs.push(bi.attribs.as_ref().clone());
        }
    }

    let mut by_block: Vec<BlockStatRow> = blk_map
        .into_iter()
        .map(|(block, acc)| {
            let mut layers: Vec<String> = acc.layers.into_iter().collect();
            layers.sort();
            BlockStatRow {
                block: block.to_owned(),
                canonical_block: acc.canonical_block.map(str::to_owned),
                count: acc.count,
                layers,
                dynamic_count: acc.dynamic_count,
                sample_attribs: acc.sample_attribs,
            }
        })
        .collect();
    by_block.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.block.cmp(&b.block)));

    Ok(Quantities {
        breakdown,
        by_block, layers: ly_map, vis_entities, total_inserts, total_length,
        skipped_nonfinite_len, xclip,
    })
}

/// Resolve the physical unit separately from the reported Model-space lengths.
pub(crate) fn resolve_length_units(
    scene: &scene_ir::NormalizedScene,
    bounds: Option<[f64; 4]>,
    explicit_to_m: Option<f64>,
    manual_scale: Option<f64>,
    include_occluded: bool,
) -> (Option<f64>, String, Option<String>, bool) {
    if explicit_to_m.is_some() {
        return (explicit_to_m, "explicit_override".into(), None, false);
    }

    let vote = detect_declared_unit_vote_from_texts(scene.unit_note_texts(include_occluded), bounds.is_some());
    // Shared with PDF `/Measure`, so an export reads the unit from the same dimensions.
    let (samples, unscoped_samples) = scene.unit_dim_samples(bounds, include_occluded);
    let header = scene.units.to_meters;
    let scene_evidence = scene.host_scale_evidence(bounds, include_occluded);
    let (to_m, cal, source, mut reason, mut conflict) =
        crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            scene.units.insunits_code,
            header,
            None,
            &vote,
            samples.as_ref(),
            scene.pdf_scale_provenance.as_ref(),
            &scene_evidence,
        );
    if reason.as_deref() == Some("no_calibrating_dimensions") {
        // A note without dimensions does not calibrate physical lengths, but it can
        // still flag that the header conversion is unsafe to use automatically.
        if matches!((header, vote.verified_len_to_m()), (Some(h), Some(n)) if (n - h).abs() / h > 0.02)
        {
            reason = Some("unit_note_conflicts_with_insunits".into());
            conflict = true;
        } else if unscoped_samples {
            reason = Some("dimension_evidence_not_isolated".into());
        }
    }
    let baseline = (to_m, cal, source, reason, conflict);
    // Share full `measure`'s manual-scale rule: an identity factor keeps the
    // calibrated unit, a header-only drawing keeps its declared header, and only a
    // factor that would stack on independent evidence needs `--unit`. The
    // lengths-only guards above (note conflicts, unisolated dimensions) already
    // replaced `no_calibrating_dimensions`, so they still fail closed here.
    let (to_m, _, source, reason, conflict) = match manual_scale {
        Some(factor) => {
            cad_scene_ir::scale_metrics::with_manual_scale(baseline, factor, header, None, &vote)
        }
        None => baseline,
    };
    (to_m, source, reason, conflict)
}

/// Whether a narrow `measure --only` projection counts block placements (`total_inserts` /
/// `by_block`). Only those responses carry the block enrichments (`dynamic_bom_variants`,
/// `overlapping_block_duplicates_count`) that describe the placements they count.
pub(crate) fn only_counts_blocks(only: &str) -> bool {
    only == "blocks"
}

/// Strongly-typed narrow measurement projection.
/// Narrow projections never emit zero-valued placeholders for unrequested areas.
pub fn measure_only_typed(
    path: &str,
    layout: &str,
    opts: &MeasureOnlyOpts<'_>,
) -> Result<MeasureOnlyOutput, crate::CadError> {
    let MeasureOnlyOpts {
        auto_rotate: rotate,
        layers,
        bbox,
        unit,
        scale,
        include_nonplot_layers: nonplot,
        include_occluded: occluded,
        only,
    } = *opts;
    if !matches!(only, "blocks" | "lengths" | "layer-areas") {
        return Err(crate::CadError::invalid_args(
            "only must be blocks, lengths or layer-areas",
        ));
    }
    let explicit_to_m = parse_explicit_unit_to_meters(unit)?;
    let factor = scale.unwrap_or(1.);
    if !factor.is_finite() || factor <= 0. {
        return Err(crate::CadError::invalid_scale(
            "--scale must be finite and > 0",
        ));
    }
    let bounds = bbox
        .map(crate::error_classify::validate_region_bbox)
        .transpose()?;
    let (doc, _, version) = crate::doc_loader::load_versioned_doc_for_layout(path, layout, None)?;
    let (active, reason, _) =
        resolve_measure_layout_with_reason(&doc.doc, layout, &build_layer_states(&doc.doc))?;
    if only == "lengths" && !cad_scene_ir::is_model_layout(&doc.doc, &active) {
        return Err(crate::CadError::invalid_args(
            "lengths requires Model. Use full measure for paper and viewport lengths",
        ));
    }
    if only == "layer-areas" && !cad_scene_ir::is_model_layout(&doc.doc, &active) {
        return Err(crate::CadError::invalid_args("layer-areas requires Model. Use full measure for paper and viewports"));
    }
    let scene = scene_ir::load_scene_snapshot(path, &active, rotate, Some((&doc, version)))?;
    drop(doc);
    let filter: HashSet<String> = layers
        .iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let scope = QuantityScope {
        effective_layout: &active,
        layer_set: &filter,
        norm_region: bounds,
        include_nonplot_layers: nonplot,
        include_occluded: occluded,
    };
    let q = collect_quantities(&scene, &scope, None, Some(only))?;
    let mut reasons = scene.quantity_degradations();
    let detail = if only == "layer-areas" {
        let mut selected: Vec<_> = filter.into_iter().collect();
        selected.sort_unstable();
        let summary = scene_ir::compute_layer_areas(&scene, &selected, bounds, nonplot, occluded);
        reasons.extend(summary.degraded_reasons.iter().cloned());
        let reliable = !summary.loops_incomplete && !crate::has_doc_completeness_degradation(&reasons);
        MeasureOnlyDetail::LayerAreas {
            by_layer: layer_rows(q.layers, &summary, factor, reliable),
            measure_scale: factor,
            measure_unit: unit.map(|u| u.trim().to_string()),
        }
    } else if only == "blocks" {
        MeasureOnlyDetail::Blocks {
            total_inserts: q.total_inserts,
            by_block: q.by_block,
        }
    } else {
        let mut rows: Vec<_> = q.layers.into_iter().collect();
        rows.sort_by(|(a, x), (b, y)| {
            y.entity_count
                .cmp(&x.entity_count)
                .then_with(|| a.cmp(b))
        });
        let by_layer = rows
            .into_iter()
            .map(|(layer, row)| MeasureOnlyLayerLengthRow {
                layer,
                entity_count: row.entity_count,
                total_length: round_sig12(row.total_length * factor),
                types: row.types,
            })
            .collect();
        let xclip = q
            .xclip
            .map(|totals| {
                totals.finish_lengths_only(
                    factor,
                    crate::has_doc_completeness_degradation(&reasons),
                )
            })
            .transpose()?;
        let (to_m, source, unavailable, conflict) =
            resolve_length_units(&scene, bounds, explicit_to_m, scale, occluded);
        if let Some(ref reason) = unavailable {
            if conflict {
                reasons.push(reason.clone());
            }
        }
        MeasureOnlyDetail::Lengths {
            total_visible_entities: q.vis_entities,
            total_linear_length: round_sig12(q.total_length * factor),
            length_basis: q.breakdown.report(factor, bounds),
            by_layer,
            xclip,
            meters_per_scaled_unit: to_m,
            scale_source: source,
            length_unit_unavailable_reason: unavailable,
            measure_scale: scale.is_some().then_some(factor),
            measure_unit: unit.map(|u| u.trim().to_string()),
        }
    };
    Ok(MeasureOnlyOutput {
        ok: true,
        active_layout: scene.active_layout.clone(),
        layout_selection_reason: reason,
        units_source: scene.units.units_source.clone(),
        units: scene.units.clone(),
        degraded: !reasons.is_empty(),
        degraded_reasons: reasons,
        depth_truncated_count: scene.depth_truncated_count,
        cycle_refs_count: scene.cycle_refs_count,
        unresolved_block_names: scene.unresolved_blocks.names.clone(),
        invalid_entities_skipped: scene.invalid_entities_skipped + q.skipped_nonfinite_len,
        detail,
    })
}

/// Compatibility JSON-Value wrapper for untouched CLI/MCP callers; delegates to
/// [`measure_only_typed`].
#[allow(clippy::too_many_arguments)]
pub fn measure_only(
    path: &str,
    layout: &str,
    rotate: bool,
    layers: &[String],
    bbox: Option<(f64, f64, f64, f64)>,
    unit: Option<&str>,
    scale: Option<f64>,
    nonplot: bool,
    occluded: bool,
    only: &str,
) -> Result<serde_json::Value, String> {
    let typed = measure_only_typed(
        path,
        layout,
        &MeasureOnlyOpts {
            auto_rotate: rotate,
            layers,
            bbox,
            unit,
            scale,
            include_nonplot_layers: nonplot,
            include_occluded: occluded,
            only,
        },
    )?;
    serde_json::to_value(typed).map_err(|e| e.to_string())
}

/// Compatibility wrapper for untouched CLI/MCP/dispatch callers; delegates to
/// [`stats_impl_with_opts`].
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
    stats_impl_with_opts(
        path_str,
        layout_arg,
        &MeasureStatsOpts {
            auto_rotate,
            layer_filter,
            region_bbox,
            unit_arg,
            scale_arg,
            include_nonplot_layers,
            gap_tol,
            include_occluded,
            skip_closed_loops: false,
        },
    )
}

fn layer_rows(
    ly_map: HashMap<String, LyAcc>,
    loop_summary: &scene_ir::CachedAllLoops,
    s_mult: f64,
    layer_areas_reliable: bool,
) -> Vec<LayerStatRow> {
    let area_scale = s_mult * s_mult;
    let default_layer_certainty = scene_ir::AreaCertainty::Exact;
    let mut by_layer: Vec<LayerStatRow> = ly_map
        .into_iter()
        .map(|(layer, acc)| {
            let ly_key = layer.to_ascii_lowercase();
            let ly_cert = if layer_areas_reliable {
                loop_summary
                    .by_layer_certainty
                    .get(&ly_key)
                    .copied()
                    .unwrap_or(default_layer_certainty)
            } else {
                loop_summary.area_certainty
            };
            let net = loop_summary.by_layer_net_area.get(&ly_key).copied().unwrap_or_default();
            LayerStatRow {
                layer,
                entity_count: acc.entity_count,
                total_length: round_sig12(acc.total_length * s_mult),
                closed_area: (layer_areas_reliable && ly_cert.is_reliable())
                    .then(|| round_sig12(net * area_scale)),
                area_certainty: ly_cert,
                types: acc.types,
            }
        })
        .collect();
    by_layer.sort_by(|a, b| {
        b.entity_count
            .cmp(&a.entity_count)
            .then_with(|| a.layer.cmp(&b.layer))
    });
    by_layer
}

fn skipped_loop_summary() -> scene_ir::LoopOverlaySummary {
    scene_ir::LoopOverlaySummary::empty_skipped()
}

pub fn stats_impl_with_opts(
    path_str: &str,
    layout_arg: &str,
    opts: &MeasureStatsOpts<'_>,
) -> Result<StatsOutput, String> {
    let MeasureStatsOpts {
        auto_rotate,
        layer_filter,
        region_bbox,
        unit_arg,
        scale_arg,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
        skip_closed_loops,
    } = *opts;
    let gap_tol = crate::error_classify::validate_gap_tol(gap_tol)?;
    let norm_region = region_bbox
        .map(crate::error_classify::validate_region_bbox)
        .transpose()?;
    let explicit_to_m = parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let (cached, _, version) =
        crate::doc_loader::load_versioned_doc_for_layout(path_str, layout_arg, None)?;
    let (effective_layout, layout_selection_reason, active_layout_per_tilemode) = {
        let doc = &cached.doc;
        let layer_states = build_layer_states(doc);
        resolve_measure_layout_with_reason(doc, layout_arg, &layer_states)?
    };
    let probe = cached.probe.for_layout(&effective_layout).into_owned();
    let scene = crate::scene_ir::load_scene_snapshot(
        path_str,
        &effective_layout,
        auto_rotate,
        Some((&cached, version)),
    )?;
    let is_paperspace = !scene.is_model_space;
    let unit_mismatch_warning = if !is_paperspace {
        detect_unit_mismatch_from_texts(
            cached.doc.header.insertion_units,
            scene.unit_note_texts(include_occluded),
        )
    } else {
        None
    };
    let layers_vec = crate::scene_ir::split_layer_filter_csv(layer_filter);
    let layer_set: HashSet<String> = layers_vec.iter().map(|s| s.to_ascii_lowercase()).collect();

    let (ps_breakdown, loop_summary) = if is_paperspace {
        let (bd, native) = crate::scene_ir::paperspace_measure_with_opts(
            &cached.doc,
            &effective_layout,
            &scene,
            &crate::scene_ir::PaperSpaceMeasureOpts {
                layers_filter: &layers_vec,
                bbox_filter: norm_region,
                include_nonplot_layers,
                include_occluded,
                unit_arg,
                scale_arg,
                gap_tol,
            },
        )?;
        drop(cached);
        (Some(bd), std::borrow::Cow::Owned(native))
    } else if skip_closed_loops {
        drop(cached);
        (None, std::borrow::Cow::Owned(skipped_loop_summary()))
    } else {
        // Model topology consumes only the immutable scene. Do not pin the
        // decoded document (or its working-set lease) during noding.
        drop(cached);
        (None, crate::scene_ir::compute_closed_loops_with_all_opts(
            &scene, &layers_vec, norm_region, gap_tol, include_nonplot_layers, include_occluded,
        ))
    };
    let scope = QuantityScope {
        effective_layout: &effective_layout,
        layer_set: &layer_set,
        norm_region,
        include_nonplot_layers,
        include_occluded,
    };
    let totals = collect_quantities(&scene, &scope, ps_breakdown.as_ref(), None)?;
    let rebar_marks = crate::plugin_host::measure_rebar_marks(&scene, &crate::plugin_host::RebarMarkScope {
        layer_set: &layer_set, bbox: norm_region, include_nonplot: include_nonplot_layers, include_occluded,
    });
    let Quantities {
        breakdown,
        by_block, layers: ly_map, vis_entities, total_inserts, total_length,
        skipped_nonfinite_len, xclip,
    } = totals;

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
    let scene_ir::AreaCalibration {
        resolved_to_m, calibrated_scale, scale_source, area_m2_unavailable_reason,
        total_net_area_m2, header_insunits_area_m2, total_net_area_m2_declared,
        area_m2_confidence, scale_zones, unit_mismatch_warning,
    } = loop_summary.calibrate_area(&scene, scene_ir::AreaScaleOptions {
        bbox: norm_region, include_occluded, explicit_to_m, scale_arg,
        unit_mismatch: unit_mismatch_warning,
    });
    let mut by_layer = layer_rows(ly_map, &loop_summary, s_mult, loop_summary.total_net_area.is_some());

    let (clustered_loop_count, touching_holes) = crate::scene_ir::loop_evidence_counts(
        ps_breakdown.as_ref().map_or(&loop_summary.rows, |ps| &ps.paper_rows),
    );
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
            bd.paper.units_source.clone(),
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
            loop_summary.degraded_reasons.clone(),
            loop_summary.area_certainty,
            loop_summary.excluded_nonplot_layers.clone(),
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

    scene.append_doc_reasons(&mut out_degraded_reasons);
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
            out_m2_reason = Some(scene_ir::loop_area_unavailable_reason(
                &out_degraded_reasons, out_m2_reason,
            ));
        }
        for row in &mut by_layer {
            row.closed_area = None;
            row.area_certainty = row.area_certainty.combine(out_area_certainty);
        }
    }

    let xclip = xclip.map(|totals| totals.finish(
        loop_summary.clip_area, s_mult,
        (out_net_area.is_some() && !out_loops_incomplete).then_some(out_area_certainty),
        crate::has_doc_completeness_degradation(&out_degraded_reasons),
    )).transpose()?;
    crate::cad_flow_step!(
        "measure.compute",
        format!("{},layout={}", crate::cad_trace::compact_path(path_str), scene.active_layout),
        format!("vis={vis_entities},inc={},net_m2={}", usize::from(out_loops_incomplete), out_net_area_m2.map_or_else(|| "none".to_owned(), |a| format!("{a:.2}")))
    );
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
        length_basis: (!is_paperspace).then(|| breakdown.report(s_mult, norm_region)),
        meters_per_scaled_unit: resolved_to_m.filter(|_| !is_paperspace),
        xclip,
        total_closed_area: out_closed_area,
        net_area_error: crate::scene_ir::NetAreaError::new(
            out_paper.as_ref().map_or(total_net_area_raw, |p| p.net_before_rounding),
            out_net_area,
            out_paper.as_ref().map_or(out_area_certainty, |p| p.area_certainty),
        ).with_union(loop_summary.overlay_error, s_mult),
        total_net_area: out_net_area,
        total_gross_area: out_gross_area,
        total_net_area_lower_bound: out_net_area_lb,
        total_gross_area_lower_bound: out_gross_area_lb,
        hatch_area: out_hatch_area,
        loops_incomplete: out_loops_incomplete,
        degraded: out_degraded,
        degraded_reasons: out_degraded_reasons,
        area_certainty: out_area_certainty,
        area_scope: if is_paperspace {
            "paper_space"
        } else {
            "all_visible_closed_loops"
        },
        area_scope_note: (!is_paperspace).then_some(
            "Includes all visible closed loops across plotted layers (e.g. grids/frames); pass --rooms for room-only architectural area.",
        ),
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
        rebar_marks,
        depth_truncated_count: scene.depth_truncated_count,
        cycle_refs_count: scene.cycle_refs_count,
        unresolved_block_names: scene.unresolved_blocks.names.clone(),
        invalid_entities_skipped: scene.invalid_entities_skipped + skipped_nonfinite_len,
        measure_unit: unit_arg.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()),
        measure_scale: scale_arg,
        paper: out_paper,
        viewports: out_viewports,
        model_visible_union: out_model_visible_union,
        gap_tol_applied: loop_summary.gap_tol_applied,
        gap_snapped_count: loop_summary.gap_tol_applied.map(|_| loop_summary.gap_snapped_count),
        clustered_loop_count,
        touching_hole_candidate_count: std::num::NonZeroUsize::new(touching_holes),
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
    pub aci: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rgb: Option<[u8; 3]>,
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
    pub aci: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rgb: Option<[u8; 3]>,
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

pub use cad_scene_ir::entity_filter::{
    entity_matches_type_filter, entity_matches_type_filter_with_text,
};

/// `--type` aliases that only the scene-IR `query` path understands. `ACAD_TABLE_CELL_DIRECT`
/// needs viewport row provenance, which `search` (over `inspect` output) does not carry, so
/// it would otherwise match nothing and silently return 0 hits.
const QUERY_ONLY_TYPES: &[&str] = &["acad_table_cell_direct"];

/// Error for a `search --type` value that is only valid for `query`, if any.
fn query_only_type_error(types: &[String]) -> Option<String> {
    let bad = types
        .iter()
        .map(|t| t.trim())
        .find(|t| QUERY_ONLY_TYPES.iter().any(|q| t.eq_ignore_ascii_case(q)))?;
    Some(format!(
        "--type {bad} is only supported by `query`; use `search --type ACAD_TABLE_CELL` or `query --type {bad}`"
    ))
}

/// Filter + cursor bundle for [`search_inspect_output_with_opts`] and [`search_file_rs_with_opts`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchFilterOpts<'a> {
    pub bbox: Option<[f64; 4]>,
    pub layers: &'a [String],
    pub types: &'a [String],
    pub offset: usize,
    pub limit: usize,
}

/// Search an inspected CAD document across texts, vertical labels, dimensions,
/// native tables, grid tables, and design notes, supporting optional spatial/layer/type filters and pagination.
pub fn search_inspect_output_with_opts(
    res: &InspectOutput,
    pattern: &str,
    is_regex: bool,
    filter: &SearchFilterOpts<'_>,
) -> Result<SearchOutput, String> {
    let SearchFilterOpts {
        bbox,
        layers,
        types,
        offset,
        limit,
    } = *filter;
    if let Some(err) = query_only_type_error(types) {
        return Err(err);
    }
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
                aci: Some(t.aci),
                rgb: t.rgb,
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
                aci: None,
                rgb: None,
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
                aci: None,
                rgb: None,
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
                aci: Some(d.aci),
                rgb: None,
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
                aci: None,
                rgb: None,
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
                    aci: None,
                    rgb: None,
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
                aci: None,
                rgb: None,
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
                    aci: None,
                    rgb: None,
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
                aci: None,
                rgb: None,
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
                    aci: None,
                    rgb: None,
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
            aci: h.aci,
            rgb: h.rgb,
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
    search_inspect_output_with_opts(
        res,
        pattern,
        is_regex,
        &SearchFilterOpts {
            offset,
            limit,
            ..SearchFilterOpts::default()
        },
    )
}

pub fn search_inspect_output(
    res: &InspectOutput,
    pattern: &str,
    is_regex: bool,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_inspect_output_paged(res, pattern, is_regex, 0, limit)
}

pub fn search_file_rs_with_opts(
    path: &str,
    pattern: &str,
    is_regex: bool,
    layout: &str,
    auto_rotate: bool,
    filter: &SearchFilterOpts<'_>,
) -> Result<SearchOutput, String> {
    let res = inspect_impl(path, layout, auto_rotate)?;
    search_inspect_output_with_opts(&res, pattern, is_regex, filter)
}

/// Compatibility wrapper for untouched CLI callers; delegates to [`search_file_rs_with_opts`].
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
    search_file_rs_with_opts(
        path,
        pattern,
        is_regex,
        layout,
        auto_rotate,
        &SearchFilterOpts {
            bbox,
            layers,
            types,
            offset,
            limit,
        },
    )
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
    search_file_rs_with_opts(
        path,
        pattern,
        is_regex,
        layout,
        auto_rotate,
        &SearchFilterOpts {
            offset,
            limit,
            ..SearchFilterOpts::default()
        },
    )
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

#[cfg(test)]
mod dynamic_block_tests;

#[cfg(test)]
mod query_only_type_tests {
    use super::query_only_type_error;

    fn types(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn search_rejects_query_only_direct_table_cell_alias() {
        let rejected: [&[&str]; 3] = [
            &["ACAD_TABLE_CELL_DIRECT"],
            &["acad_table_cell_direct"],
            &["TEXT", " Acad_Table_Cell_Direct "],
        ];
        for req in rejected {
            let err = query_only_type_error(&types(req)).expect("query-only alias rejected");
            assert!(err.contains("only supported by `query`"), "{err}");
            assert!(err.contains("ACAD_TABLE_CELL"), "{err}");
        }
        let accepted: [&[&str]; 5] = [
            &[],
            &["ACAD_TABLE_CELL"],
            &["TEXT", "native_table"],
            &["ACAD_TABLE_CELL_DIRECTX"],
            &[""],
        ];
        for req in accepted {
            assert_eq!(query_only_type_error(&types(req)), None, "{req:?}");
        }
    }
}

#[cfg(test)]
mod layer_rows_tests {
    use super::*;

    fn walls_layer() -> HashMap<String, LyAcc> {
        HashMap::from([(
            "Walls".to_owned(),
            LyAcc { entity_count: 2, total_length: 10.0, types: BTreeMap::new() },
        )])
    }

    /// Fast Web stats skip polygonization; per-layer rows must withhold area, never report 0.
    #[test]
    fn skipped_loops_withhold_layer_closed_area() {
        let skipped = skipped_loop_summary();
        let rows = layer_rows(walls_layer(), &skipped, 2.0, skipped.total_net_area.is_some());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].closed_area, None);
        assert_eq!(rows[0].area_certainty, scene_ir::AreaCertainty::Unavailable);
        assert_eq!(rows[0].total_length, 20.0);
    }

    /// Reliable loops keep the per-layer net area, scaled by the squared length factor.
    #[test]
    fn reliable_loops_scale_layer_net_area() {
        let mut loops = skipped_loop_summary();
        loops.total_net_area = Some(3.0);
        loops.area_certainty = scene_ir::AreaCertainty::Exact;
        loops.by_layer_net_area.insert("walls".to_owned(), 3.0);
        let rows = layer_rows(walls_layer(), &loops, 2.0, loops.total_net_area.is_some());
        assert_eq!(rows[0].closed_area, Some(12.0));
        assert_eq!(rows[0].area_certainty, scene_ir::AreaCertainty::Exact);
    }
}
