use acadrust::{CadDocument, EntityType, Handle};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::dimensions_scale::{
    bind_dim_targets_rs, estimate_cad_text_width, CalloutClusterItem, DesignNoteBlock,
    GridTableItem, InspectOutput, NativeTableItem, PaperLayoutSummary, TextRowItem,
    TitleBlockInfo, VerticalLabelItem,
};
use crate::doc_loader::{entity_is_visible, CachedCadDoc, ProbeInfo};
use crate::geometry_core::{
    compute_smart_bbox_rs, detect_ucs_deg, layout_entities, BBoxDict, LayoutSummary, TextItem,
};
use crate::titleblock_tables::{
    extract_design_notes_rs, extract_grid_tables_rs, extract_title_block_layered_with_aliases_rs,
    TitleBlockLayeredInput,
};
use crate::{
    batch_frames, cad_protocol, fidelity_ext, rich_ir, scene_ir, LayerState, MAX_BLOCK_DEPTH,
};

mod context;
pub(crate) mod diagnostics;
mod entity_extract;
mod layout_analysis;
mod table_extract;
mod walk_bridge;
#[cfg(test)]
#[path = "inspect_engine/tests.rs"]
mod unresolved_insert_tests;

pub(crate) use context::{resolve_primary_style_font, DocViewContext, Rotation2D};
use context::ExtractionAccum;
use diagnostics::{collect_inspect_diagnostics, DiagnosticsInput};
use layout_analysis::{
    analyze_layout_semantics, apply_wipeout_and_xref_texts, LayoutAnalysisInput, LayoutFieldNeeds,
};
use scene_ir::SceneMat2D;

// ---------------------------------------------------------------------------
// Core inspect & stats implementations
// ---------------------------------------------------------------------------
#[inline]
pub(crate) fn norm_coord(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

pub fn inspect_impl(path_str: &str, layout_arg: &str, auto_rotate: bool) -> Result<InspectOutput, String> {
    inspect_impl_with_opts(path_str, layout_arg, auto_rotate, false)
}

pub fn inspect_impl_with_opts(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    include_occluded: bool,
) -> Result<InspectOutput, String> {
    let cached = crate::doc_loader::load_cad_doc_for_layout_cached(path_str, layout_arg)?;
    inspect_doc_rs_with_opts(
        path_str,
        &cached.doc,
        cached.probe.for_layout(layout_arg).into_owned(),
        layout_arg,
        auto_rotate,
        include_occluded,
    )
}

pub(crate) fn count_block_limits_rec(
    doc: &CadDocument,
    block_name: &str,
    layer_states: &HashMap<String, LayerState>,
    depth: usize,
    stack: &mut Vec<String>,
    memo: &mut HashMap<(String, usize), (usize, usize)>,
    steps: &mut usize,
) -> (usize, usize, Option<usize>) {
    const MAX_LIMIT_SCAN_STEPS: usize = 250_000;
    match cad_kernel::check_block_expand(depth, block_name, stack) {
        cad_kernel::BlockExpandGuard::EmptyName => return (0, 0, None),
        cad_kernel::BlockExpandGuard::DepthExceeded => return (1, 0, None),
        cad_kernel::BlockExpandGuard::CycleDetected => {
            let cycle_idx = stack.iter().position(|s| s.eq_ignore_ascii_case(block_name));
            return (0, 1, cycle_idx);
        }
        cad_kernel::BlockExpandGuard::Allow => {}
    }
    let key = block_name.to_ascii_lowercase();
    let rem = MAX_BLOCK_DEPTH - depth;
    if let Some(&(t, c)) = memo.get(&(key.clone(), rem)) {
        return (t, c, None);
    }
    if *steps >= MAX_LIMIT_SCAN_STEPS {
        return (1, 0, None);
    }
    *steps += 1;
    let Some(br) = doc.block_records.get(block_name) else {
        return (0, 0, None);
    };
    let my_idx = stack.len();
    stack.push(key.clone());
    let mut trunc = 0usize;
    let mut cycles = 0usize;
    let mut min_cycle: Option<usize> = None;
    for &h in &br.entity_handles {
        let Some(e) = doc.get_entity(h) else {
            continue;
        };
        if !entity_is_visible(e, layer_states) {
            continue;
        };
        if let Some(ins) = cad_kernel::as_insert(e) {
            let (t, c, cyc) = count_block_limits_rec(
                doc,
                &ins.block_name,
                layer_states,
                depth + 1,
                stack,
                memo,
                steps,
            );
            trunc = trunc.saturating_add(t);
            cycles = cycles.saturating_add(c);
            if let Some(idx) = cyc {
                min_cycle = Some(min_cycle.map_or(idx, |cur| cur.min(idx)));
            }
        }
    }
    stack.pop();
    if *steps < MAX_LIMIT_SCAN_STEPS && min_cycle.is_none_or(|idx| idx >= my_idx) {
        memo.insert((key, rem), (trunc, cycles));
    }
    (trunc, cycles, min_cycle.filter(|&idx| idx < my_idx))
}

pub(crate) fn count_block_limits(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
) -> (usize, usize) {
    let mut stack = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);
    let mut memo: HashMap<(String, usize), (usize, usize)> = HashMap::new();
    let mut steps = 0usize;
    let mut trunc = 0usize;
    let mut cycles = 0usize;
    for &e in ents {
        if let Some(ins) = cad_kernel::as_insert(e) {
            let (t, c, _) = count_block_limits_rec(
                doc,
                &ins.block_name,
                layer_states,
                0,
                &mut stack,
                &mut memo,
                &mut steps,
            );
            trunc = trunc.saturating_add(t);
            cycles = cycles.saturating_add(c);
        }
    }
    (trunc, cycles)
}

/// Inspect an already-loaded [`CadDocument`] without inserting it into [`CORE_DOC_CACHE`].
pub fn inspect_doc_rs(
    path_str: &str,
    doc: &CadDocument,
    probe: ProbeInfo,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<InspectOutput, String> {
    inspect_doc_rs_with_opts(path_str, doc, probe, layout_arg, auto_rotate, false)
}

/// Parse an optional comma-separated `--fields` list into a lookup set.
pub use crate::json_projection::parse_fields_set;

pub fn inspect_doc_rs_with_opts(
    path_str: &str,
    doc: &CadDocument,
    probe: ProbeInfo,
    layout_arg: &str,
    auto_rotate: bool,
    include_occluded: bool,
) -> Result<InspectOutput, String> {
    inspect_doc_rs_with_aliases(
        path_str,
        doc,
        probe,
        layout_arg,
        auto_rotate,
        include_occluded,
        None,
    )
}

pub fn inspect_doc_rs_with_aliases(
    path_str: &str,
    doc: &CadDocument,
    probe: ProbeInfo,
    layout_arg: &str,
    auto_rotate: bool,
    include_occluded: bool,
    tb_aliases: Option<Arc<cad_protocol::TitleBlockAliasMap>>,
) -> Result<InspectOutput, String> {
    inspect_with_rows(
        path_str,
        doc,
        probe,
        InspectRunOptions {
            layout_arg,
            exact_raw_layout: false,
            auto_rotate,
            include_occluded,
            retain_rows: true,
            discover_paper: true,
            tb_aliases,
            field_needs: LayoutFieldNeeds::ALL,
        },
    )
}

/// Options for [`inspect_for_output_with_aliases`].
pub struct InspectOutputOpts<'a> {
    pub layout: &'a str,
    pub rotate: bool,
    pub include_occluded: bool,
    pub fields: Option<&'a str>,
    pub include_entities: bool,
    pub single_layout: bool,
    pub exact_raw_layout: bool,
    pub tb_aliases: Option<Arc<cad_protocol::TitleBlockAliasMap>>,
}

/// CLI and MCP share a document snapshot and only retain rows needed for frame detection or output.
pub fn inspect_for_output(
    file: &str,
    cached: &CachedCadDoc,
    layout: &str,
    rotate: bool,
    include_occluded: bool,
    fields: Option<&str>,
    include_entities: bool,
) -> Result<(InspectOutput, Option<batch_frames::FramesOutput>), String> {
    inspect_for_output_with_aliases(
        file,
        cached,
        InspectOutputOpts {
            layout,
            rotate,
            include_occluded,
            fields,
            include_entities,
            single_layout: true,
            exact_raw_layout: false,
            tb_aliases: None,
        },
    )
}

/// Skip paper discovery when the caller already visits each tab separately.
pub fn inspect_for_output_scoped(
    file: &str,
    cached: &CachedCadDoc,
    layout: &str,
    rotate: bool,
    include_occluded: bool,
    fields: Option<&str>,
    include_entities: bool,
    single_layout: bool,
) -> Result<(InspectOutput, Option<batch_frames::FramesOutput>), String> {
    inspect_for_output_with_aliases(
        file,
        cached,
        InspectOutputOpts {
            layout,
            rotate,
            include_occluded,
            fields,
            include_entities,
            single_layout,
            exact_raw_layout: false,
            tb_aliases: None,
        },
    )
}

/// Inspect a layout with explicit optional compiled [`TitleBlockAliasMap`] (zero TLS dependency).
pub fn inspect_for_output_with_aliases(
    file: &str,
    cached: &CachedCadDoc,
    opts: InspectOutputOpts<'_>,
) -> Result<(InspectOutput, Option<batch_frames::FramesOutput>), String> {
    // Frame detection needs the same block boxes as the inspection before it.
    cad_scene_ir::explode::with_shared_expansions(&cached.doc, || {
        inspect_and_detect_frames(file, cached, opts)
    })
}

fn inspect_and_detect_frames(
    file: &str,
    cached: &CachedCadDoc,
    opts: InspectOutputOpts<'_>,
) -> Result<(InspectOutput, Option<batch_frames::FramesOutput>), String> {
    let selected = parse_fields_set(opts.fields);
    let wants = |key: &str| selected.as_ref().is_none_or(|set| set.contains(key));
    let frames = wants("frames") || wants("sub_views");
    let rows = opts.include_entities && wants("entity_rows");
    let discover_paper =
        opts.single_layout && (wants("paper_layouts_summary") || wants("other_layouts"));
    let need_callouts = wants("callout_clusters");
    let need_degraded = wants("degraded") || wants("degraded_reasons");
    let need_notes = selected.as_ref().is_none_or(crate::json_projection::wants_design_notes)
        || need_callouts
        || wants("calibrated_scale")
        || need_degraded;
    let need_title_block = wants("title_block") || need_notes || frames;
    let need_ole = wants("ole_tables") || need_notes || need_degraded || frames;
    let need_grid_tables = wants("grid_tables")
        || wants("grid_tables_total")
        || wants("grid_tables_truncated")
        || wants("grid_tables_skipped_reason")
        || wants("diagonal_headers")
        || wants("stitched_tables")
        || need_title_block
        || need_degraded
        || frames;
    // `dims[].bound_targets` is reported by `dims` and carried into the frame sections.
    let need_dim_binding = wants("dims") || frames;
    // Consumers of the deduplicated/stitched text view: the semantic analyzers, the dimension
    // binder, and the diagnostics derived from it (`needs_oda_fallback` / `oda_fallback_reason`
    // weigh the text count, `unit_mismatch_warning` scans the texts; `diagonal_headers` and
    // `degraded` are already covered by `need_grid_tables`). The physical `texts` field needs
    // no entry: the lossless view is always built because `texts_total` is always projected.
    let need_dedup_texts = need_dim_binding
        || wants("text_rows")
        || wants("vertical_labels")
        || wants("needs_oda_fallback")
        || wants("oda_fallback_reason")
        || wants("unit_mismatch_warning")
        || need_grid_tables
        || need_title_block
        || need_notes
        || need_callouts;
    let field_needs = LayoutFieldNeeds {
        dim_binding: need_dim_binding,
        dedup_texts: need_dedup_texts,
        text_rows: wants("text_rows"),
        vertical_labels: wants("vertical_labels"),
        grid_tables: need_grid_tables,
        title_block: need_title_block,
        design_notes: need_notes,
        callout_clusters: need_callouts,
        ole_tables: need_ole,
    };
    let mut res = inspect_with_rows(
        file,
        &cached.doc,
        cached.probe.for_layout(opts.layout).into_owned(),
        InspectRunOptions {
            layout_arg: opts.layout,
            exact_raw_layout: opts.exact_raw_layout,
            auto_rotate: opts.rotate,
            include_occluded: opts.include_occluded,
            retain_rows: rows || frames,
            discover_paper,
            tb_aliases: opts.tb_aliases,
            field_needs,
        },
    )?;
    let detected = if frames && res.visible_entities > 0 {
        crate::cache_version::check_cancelled()?;
        Some(batch_frames::detect_frames_from_loaded(
            file,
            &cached.doc,
            &res,
            opts.layout,
            opts.rotate,
        )?)
    } else {
        None
    };
    if !rows {
        res.entity_rows = Vec::new();
    }
    crate::cad_flow_step!(
        "inspect.run",
        format!("{},layout={}", crate::cad_trace::compact_path(file), opts.layout),
        format!(
            "layout={},vis={},texts={},tables={},frames={}",
            res.active_layout,
            res.visible_entities,
            res.texts.len(),
            res.native_tables.len() + res.grid_tables.len(),
            detected.as_ref().map_or(0, |f| f.frame_count)
        )
    );
    Ok((res, detected))
}

struct InspectRunOptions<'a> {
    layout_arg: &'a str,
    exact_raw_layout: bool,
    auto_rotate: bool,
    include_occluded: bool,
    retain_rows: bool,
    discover_paper: bool,
    tb_aliases: Option<Arc<cad_protocol::TitleBlockAliasMap>>,
    field_needs: LayoutFieldNeeds,
}

impl<'a> InspectRunOptions<'a> {
    fn layout_selector(&self) -> cad_scene_ir::geometry_core::LayoutSelector<'a> {
        if self.exact_raw_layout {
            cad_scene_ir::geometry_core::LayoutSelector::ExactRaw(self.layout_arg)
        } else {
            cad_scene_ir::geometry_core::LayoutSelector::Selector(self.layout_arg)
        }
    }
}

/// Thin delegation to [`SceneMat2D::apply`] (zero hand-rolled affine math).
#[inline]
fn affine_apply(m: SceneMat2D, x: f64, y: f64) -> (f64, f64) {
    m.apply(x, y)
}

/// Shared full-2D-affine annotative evaluator invoked by [`walk_bridge::InspectWalkHooks`]
/// across top-level ModelSpace, nested blocks, PaperSpace, and PaperSpace viewports.
#[inline]
pub(super) fn eval_inspect_annotative_mat2d(
    ctx: &DocViewContext<'_>,
    entity: &EntityType,
) -> Option<cad_kernel::mat2d::KernelMat2D> {
    crate::scene_ir::evaluate_entity_annotative_mat2d(
        ctx.doc,
        entity,
        ctx.anno_active_scale_name.as_str(),
    )
}

/// Per-cell nested `XCLIP` placement via composed 2D affine matrix (`parent_mat * cell.mat4`).
#[inline]
pub(super) fn place_nested_xclip(
    clip: &crate::scene_ir::XClipPoly,
    next_mat: SceneMat2D,
) -> cad_kernel::expander::WalkXClip {
    cad_kernel::expander::WalkXClip {
        polygon: clip.placed(|x, y| affine_apply(next_mat, x, y)),
        inverted: clip.inverted,
    }
}

/// Per-cell root `XCLIP` placement for active-layout and PaperSpace `INSERT`/`MINSERT` cells.
#[inline]
pub(super) fn place_root_xclip(
    clip: &crate::scene_ir::XClipPoly,
    cell: &cad_kernel::InsertCellSe3,
) -> cad_kernel::expander::WalkXClip {
    cad_kernel::expander::WalkXClip {
        polygon: clip.placed(|x, y| cell.mat4.apply_xy(x, y)),
        inverted: clip.inverted,
    }
}

/// Stage 1: Traverse active layout entities (top-level + nested blocks + PaperSpace viewports)
/// in `SORTENTSTABLE` order via the single workspace [`cad_kernel::expander::SceneWalker`].
fn extract_active_layout_entities<'doc>(
    ctx: &DocViewContext<'doc>,
    raw_layout: &str,
    br_h: Handle,
    ents: &[&'doc EntityType],
    retain_rows: bool,
    blk_visit_budget: &mut usize,
    accum: &mut ExtractionAccum,
) -> Result<(), String> {
    let outcome = walk_bridge::walk_active_layout(
        ctx,
        raw_layout,
        br_h,
        ents,
        retain_rows,
        blk_visit_budget,
        accum,
    )?;
    accum.unresolved_blocks.extend(outcome.unresolved_blocks);
    Ok(())
}

/// Stage 5: Discover PaperSpace layout title blocks / tables / notes (and merge into active
/// Model output in `auto`/hybrid mode) via the single workspace [`cad_kernel::expander::SceneWalker`].
fn collect_paper_layouts_summary(
    ctx: &DocViewContext<'_>,
    layouts: &[LayoutSummary],
    hybrid: bool,
    blk_visit_budget: &mut usize,
    accum: &mut ExtractionAccum,
    sem: &mut layout_analysis::LayoutSemanticResult,
) -> Result<Vec<PaperLayoutSummary>, String> {
    let mut paper_layouts_summary: Vec<PaperLayoutSummary> = Vec::new();

    for ls_sum in layouts {
        crate::cache_version::check_cancelled()?;
        if ls_sum.raw_name.eq_ignore_ascii_case("Model") || ls_sum.entities == 0 {
            continue;
        }
        let ps_ents = layout_entities(ctx.doc, ls_sum.block_handle);
        let ps = walk_bridge::walk_paper_summary(
            ctx,
            &ls_sum.name,
            ls_sum.block_handle,
            &ps_ents,
            blk_visit_budget,
            accum,
        )?;
        let ps_banners_filtered = ps.banners_filtered;
        let ps_texts = ps.texts;
        let ps_native_tables = ps.native_tables;
        let ps_boxes = ps.boxes;
        if hybrid {
            accum.proxy_banners_filtered.add(ps_banners_filtered);
            // Hybrid output merges this layout's content, so its dangling references degrade it
            // too; explicit Model only lists PaperSpace summaries and keeps its own diagnostics.
            accum.unresolved_blocks.extend(ps.unresolved_blocks);
        }
        if ps_texts.is_empty() && ps_native_tables.is_empty() {
            continue;
        }
        let ps_texts = dedup_and_stitch_texts_rs(ps_texts);
        let ps_bbox = compute_smart_bbox_rs(&ps_boxes);
        let (mut ps_grid_tables, ps_gt_tot, ps_gt_trunc, _) = extract_grid_tables_rs(
            ctx.doc,
            &ps_ents,
            &ctx.layer_states,
            &ps_texts,
            &ps_native_tables,
            ps_bbox.as_ref(),
            false,
            1.0,
            0.0,
        );
        for gt in &mut ps_grid_tables {
            gt.space = Some(ls_sum.name.clone());
        }
        let mut ps_pslg_capped = false;
        let ps_tb = extract_title_block_layered_with_aliases_rs(
            &TitleBlockLayeredInput {
                doc: ctx.doc,
                decode_ctx: &ctx.decode_ctx,
                ents: &ps_ents,
                layer_states: &ctx.layer_states,
                text_style_fonts: &ctx.text_style_fonts,
                blk_bboxes: &ctx.blk_bboxes,
                texts: &ps_texts,
                grid_tables: &ps_grid_tables,
                native_tables: &ps_native_tables,
                bbox: ps_bbox.as_ref(),
                do_rot: false,
                cos_a: 1.0,
                sin_a: 0.0,
            },
            ctx.tb_aliases.as_deref(),
            &mut ps_pslg_capped,
        );
        if hybrid && ps_pslg_capped {
            sem.pslg_budget_capped = true;
        }
        let mut ps_notes = extract_design_notes_rs(
            &ps_texts,
            &ps_grid_tables,
            &ps_native_tables,
            &[],
            ps_tb.as_ref(),
        );
        for dn in &mut ps_notes {
            dn.space = Some(ls_sum.name.clone());
        }
        paper_layouts_summary.push(PaperLayoutSummary {
            name: ls_sum.name.clone(),
            title_block: ps_tb,
            design_notes_count: ps_notes.len(),
            grid_tables_count: ps_grid_tables.len(),
            native_tables_count: ps_native_tables.len(),
            native_table_titles: ps_native_tables
                .iter()
                .filter_map(|t| t.table_title.clone())
                .collect(),
            title_block_budget_capped: ps_pslg_capped,
            block_handle: ls_sum.block_handle,
        });
        if !hybrid {
            continue;
        }
        sem.grid_tables_total += ps_gt_tot;
        let remaining = 64usize.saturating_sub(sem.grid_tables.len());
        sem.grid_tables_truncated |= ps_gt_trunc || ps_grid_tables.len() > remaining;
        ps_grid_tables.truncate(remaining);
        // Stitch only the published chunks, while the source tab is still unambiguous.
        sem.stitched_tables.extend(crate::advanced_tables::stitch_split_tables_rs(
            &ps_grid_tables,
            &ps_native_tables,
        ));
        accum.native_tables.extend(ps_native_tables);
        sem.grid_tables.extend(ps_grid_tables);
        sem.design_notes.extend(ps_notes);
    }

    if hybrid && !paper_layouts_summary.is_empty() {
        crate::advanced_tables::sort_stitched_tables(&mut sem.stitched_tables);
    }
    Ok(paper_layouts_summary)
}

/// Top-level inspection pipeline orchestrator (`DocViewContext` -> active layout extraction ->
/// WIPEOUT/XREF sync -> smart bbox & dim binding -> semantic layout analysis -> PaperSpace
/// discovery -> diagnostics & `InspectOutput`).
fn inspect_with_rows(
    path_str: &str,
    doc: &CadDocument,
    probe: ProbeInfo,
    opts: InspectRunOptions<'_>,
) -> Result<InspectOutput, String> {
    crate::ensure_domain_hooks_registered();
    crate::doc_loader::with_doc_scene_scope(doc, || {
        inspect_with_rows_inner(path_str, doc, probe, opts)
    })
}

fn inspect_with_rows_inner(
    path_str: &str,
    doc: &CadDocument,
    probe: ProbeInfo,
    opts: InspectRunOptions<'_>,
) -> Result<InspectOutput, String> {
    crate::cache_version::check_cancelled()?;
    crate::cad_trace!("inspect.extract", "retain_rows" => opts.retain_rows);
    crate::doc_loader::check_non_pageable_model_budget(doc)?;
    let _inspection =
        crate::memory_budget::reserve("inspect", doc.entities().count().saturating_mul(512))?;
    let path = Path::new(path_str);
    // XREFs resolve from the scene's host path under the same sandbox policy, so the texts
    // and the document identity derived from the tracked dependencies match the scene.
    let host = scene_ir::scene_host_path(path);
    let policy = fidelity_ext::current_xref_sandbox_policy(&host);
    let mut deps = fidelity_ext::XrefDependencies::default();

    let mut ctx = DocViewContext::new(doc, Some(path));
    ctx.set_tb_aliases(opts.tb_aliases.clone());
    let (raw_layout, br_h, ents, layouts, layout_selection_reason) =
        cad_scene_ir::geometry_core::resolve_layout_with_selector(doc, opts.layout_selector(), &ctx.layer_states)
            .map_err(String::from)?;
    let ucs_deg = if opts.auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &ctx.layer_states)
    } else {
        0.0
    };
    ctx.set_rotation(Rotation2D::from_ucs_deg(ucs_deg));

    let mut accum = ExtractionAccum::with_capacity(ents.len(), opts.retain_rows);
    let mut blk_visit_budget: usize = crate::doc_loader::walk_entity_cap();

    extract_active_layout_entities(
        &ctx,
        &raw_layout,
        br_h,
        &ents,
        opts.retain_rows,
        &mut blk_visit_budget,
        &mut accum,
    )?;

    crate::cache_version::check_cancelled()?;
    let (wipeout_xref, dedup_texts, lossless_texts, stitched_tokens_total) =
        prepare_inspect_texts(
            &ctx,
            &layout_analysis::WipeoutXrefOpts {
                path_str,
                host: &host,
                raw_layout: &raw_layout,
                auto_rotate: opts.auto_rotate,
                include_occluded: opts.include_occluded,
                policy: &policy,
            },
            opts.field_needs.dedup_texts,
            &mut deps,
            &mut accum.texts,
        )?;
    accum
        .dims
        .sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));

    let xrefs: Vec<String> = doc
        .block_records
        .iter()
        .filter(|b| fidelity_ext::is_xref_block(b))
        .map(|b| b.name.clone())
        .collect();

    let bbox_details = rich_ir::normalize::compute_smart_bbox_details_for_inspect(
        doc,
        path,
        &ctx.decode_ctx,
        &raw_layout,
        &ents,
        &ctx.layer_states,
        &ctx.blk_bboxes,
        &ctx.xclip_index,
        ctx.rotation.cos_a,
        ctx.rotation.sin_a,
        ctx.rotation.do_rot,
        accum.framing_entities,
        &mut accum.boxes,
        &mut accum.box_is_text,
    );
    let sheet_bbox =
        bbox_details.map(|r| BBoxDict::from_bounds(r.sheet.0, r.sheet.1, r.sheet.2, r.sheet.3));
    let extents_bbox = bbox_details
        .map(|r| BBoxDict::from_bounds(r.extents.0, r.extents.1, r.extents.2, r.extents.3));
    let bbox_outliers_excluded = bbox_details.map(|r| r.outliers_excluded).unwrap_or(0);
    let excluded_outlier_clusters = bbox_details
        .map(|r| r.excluded_outlier_clusters)
        .unwrap_or(0);
    let bbox = sheet_bbox.clone();
    accum.boxes = Vec::new();
    accum.box_is_text = Vec::new();
    if opts.field_needs.dim_binding {
        bind_dim_targets_rs(
            &mut accum.dims,
            &accum.geom_anchors,
            &dedup_texts,
            bbox.as_ref(),
        );
    }

    let mut sem = analyze_layout_semantics(
        &ctx,
        &LayoutAnalysisInput {
            path: path_str,
            raw_layout: &raw_layout,
            ents: &ents,
            visible_entities: accum.visible_entities,
            lossless_texts: &lossless_texts,
            dedup_texts: &dedup_texts,
            native_tables: &accum.native_tables,
            bbox: bbox.as_ref(),
            field_needs: opts.field_needs,
        },
    )?;

    // Auto Model retains its historical hybrid output. Explicit Model only advertises
    // paper content in summaries. The "all" caller already inspects each layout.
    let hybrid = !opts.exact_raw_layout
        && (opts.layout_arg.is_empty() || opts.layout_arg.eq_ignore_ascii_case("auto"));
    let paper_layouts_summary =
        if (hybrid || opts.discover_paper) && raw_layout.eq_ignore_ascii_case("Model") {
            collect_paper_layouts_summary(
                &ctx,
                &layouts,
                hybrid,
                &mut blk_visit_budget,
                &mut accum,
                &mut sem,
            )?
        } else {
            Vec::new()
        };

    let diag = collect_inspect_diagnostics(
        &ctx,
        &DiagnosticsInput {
            path,
            probe: &probe,
            raw_layout: &raw_layout,
            ents: &ents,
            layouts: &layouts,
            paper_layouts_summary: &paper_layouts_summary,
            dedup_texts: &dedup_texts,
            grid_tables: &sem.grid_tables,
            grid_tables_skipped_reason: sem.grid_tables_skipped_reason.as_deref(),
            design_notes: &sem.design_notes,
            ole_tables: &sem.ole_tables,
            xref_cycle_cnt: wipeout_xref.xref_cycle_cnt,
            pslg_budget_capped: sem.pslg_budget_capped,
        },
        &mut accum,
    );

    let doc_id = match crate::doc_loader::request_host_version(path_str) {
        Some(version) => Some(
            crate::doc_loader::derive_request_identity(path_str, version, &deps, &policy, &host)?.0,
        ),
        None => None,
    };

    let entity_rows = accum.entity_rows;

    crate::cache_version::check_cancelled()?;
    Ok(InspectOutput {
        ok: true,
        doc_id,
        probe,
        active_layout: ctx.decode_ctx.decode_text(&raw_layout, ""),
        raw_layout,
        layout_selection_reason,
        ucs_deg,
        visible_entities: accum.visible_entities,
        bbox,
        sheet_bbox,
        extents_bbox,
        bbox_outliers_excluded,
        excluded_outlier_clusters,
        layouts,
        rich_other_layouts: diag.rich_other_layouts,
        other_layouts: diag.other_layouts,
        entity_types: accum.entity_types,
        layers_counts: accum.layers_counts,
        aci_counts: accum.aci_counts,
        linetype_counts: accum.linetype_counts,
        texts: lossless_texts,
        text_rows: sem.text_rows,
        vertical_labels: sem.vertical_labels,
        callout_clusters: sem.callout_clusters,
        dims: accum.dims,
        native_tables: accum.native_tables,
        grid_tables: sem.grid_tables,
        grid_tables_total: sem.grid_tables_total,
        grid_tables_truncated: sem.grid_tables_truncated,
        grid_tables_skipped_reason: sem.grid_tables_skipped_reason,
        design_notes: sem.design_notes,
        title_block: sem.title_block,
        xrefs,
        has_3d: accum.has_3d,
        needs_oda_fallback: diag.needs_oda_fallback,
        oda_fallback_reason: diag.oda_fallback_reason,
        degraded: diag.degraded,
        degraded_reasons: diag.degraded_reasons,
        degraded_hints: Vec::new(),
        calibrated_scale: diag.calibrated_scale,
        warning_counts: accum.warning_counts,
        warning_samples: accum.warning_samples,
        entity_rows,
        entity_rows_total: accum.entity_rows_total,
        geodata: diag.geodata,
        diagonal_headers: diag.diagonal_headers,
        stitched_tables: sem.stitched_tables,
        ole_tables: sem.ole_tables,
        xref_status: diag.xref_status,
        missing_shx_fonts: diag.missing_shx_fonts,
        rebar_font_inferred_by_name: diag.rebar_font_inferred_by_name,
        undecodable_percent_codes: diag.undecodable_percent_codes,
        unit_mismatch_warning: diag.unit_mismatch_warning,
        depth_truncated_count: diag.depth_truncated_count,
        cycle_refs_count: diag.cycle_refs_count,
        stitched_tokens_total,
        occluded_entities_count: wipeout_xref.occluded_entities_count,
        paper_layouts_summary,
        dynamic_fields: diag.dynamic_fields,
        layout_rot_rad: sem.layout_rot_rad,
        layout_canon_bbox: sem.layout_canon_bbox,
        layout_canon_grid_bboxes: sem.layout_canon_grid_bboxes,
        layout_canon_note_bboxes: sem.layout_canon_note_bboxes,
        layout_canon_tb_bbox: sem.layout_canon_tb_bbox,
    })
}

/// Resolve the shared WIPEOUT/XREF scene and build the text views of one inspected layout.
///
/// [`apply_wipeout_and_xref_texts`] always runs, whatever `--fields` selects: the tracked scene
/// build records the XREF closure in `deps` (the `v2:` `doc_id` is derived from it; skipping it
/// collapses a closure's identity to the bare host token), reports the XREF cycle count and the
/// WIPEOUT occlusion count, and filters/projects the physical texts behind the always-projected
/// `texts_total` / `stitched_tokens_total`. Only the deduplicated/stitched view, consumed solely
/// by internal analyzers, is skipped when `need_dedup_texts` is false.
///
/// Returns `(wipeout_xref, dedup_texts, lossless_texts, stitched_tokens_total)`.
fn prepare_inspect_texts(
    ctx: &DocViewContext<'_>,
    opts: &layout_analysis::WipeoutXrefOpts<'_>,
    need_dedup_texts: bool,
    deps: &mut fidelity_ext::XrefDependencies,
    texts: &mut Vec<TextItem>,
) -> Result<(layout_analysis::WipeoutXrefResult, Vec<TextItem>, Vec<TextItem>, usize), crate::CadError> {
    let wipeout_xref = apply_wipeout_and_xref_texts(ctx, opts, deps, texts)?;
    let raw = std::mem::take(texts);
    let dedup_texts = if need_dedup_texts {
        dedup_and_stitch_texts_rs(raw.clone())
    } else {
        Vec::new()
    };
    let (lossless_texts, stitched_tokens_total) = prepare_lossless_texts_rs(raw);
    Ok((wipeout_xref, dedup_texts, lossless_texts, stitched_tokens_total))
}

pub use crate::json_projection::truncate_json_array;

/// Compatibility wrapper delegating to [`crate::response_envelope::format_inspect_typed_value`].
pub fn format_inspect_obj_value(
    res: &InspectOutput,
    fields: Option<&str>,
    full: bool,
    max_texts: usize,
    include_entities: bool,
) -> serde_json::Value {
    crate::response_envelope::format_inspect_typed_value(
        res,
        res.doc_id.clone(),
        &crate::response_envelope::InspectFormatOpts {
            frames_out: None,
            fields,
            full,
            max_texts,
            include_entities,
            native: None,
        },
        crate::elicitation_eval::ContextEnvelope::default(),
    )
}

/// Compatibility helper attaching a typed [`crate::response_envelope::InspectFramesSection`]
/// (and merging `frames.degradation` into `degraded_reasons`) onto an existing inspect JSON map.
pub fn attach_frames_to_inspect_obj(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    fr: &batch_frames::FramesOutput,
) {
    obj.insert("multi_frame".into(), serde_json::Value::Bool(fr.frame_count > 1));
    if fr.degradation.degraded {
        obj.insert("degraded".into(), serde_json::Value::Bool(true));
        let entry = obj
            .entry("degraded_reasons")
            .or_insert_with(|| serde_json::json!([]));
        if let Some(arr) = entry.as_array_mut() {
            for r in &fr.degradation.degraded_reasons {
                if !arr.iter().any(|v| v.as_str() == Some(r.as_str())) {
                    arr.push(serde_json::json!(r));
                }
            }
        }
        if obj.contains_key("degraded_hints") {
            crate::agent_hints::attach_degraded_hints_map(obj);
        }
    }
    let section = crate::response_envelope::InspectFramesSection::from_frames(fr);
    obj.insert(
        "frames".into(),
        serde_json::to_value(&section).unwrap_or_else(|_| serde_json::json!({})),
    );
    if !fr.sub_views.is_empty() {
        obj.insert("sub_views".into(), serde_json::json!(fr.sub_views));
    }
}

/// Compatibility wrapper delegating to [`crate::json_projection::apply_inspect_token_budget_map`].
pub fn apply_inspect_token_budget(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    budget_tokens: usize,
    file_hint: &str,
) {
    crate::json_projection::apply_inspect_token_budget_map(obj, budget_tokens, file_hint);
}

/// Compatibility wrapper delegating to [`crate::json_projection::apply_multi_layout_token_budget_map`].
pub fn apply_multi_layout_inspect_token_budget(
    root_inspect: &mut serde_json::Map<String, serde_json::Value>,
    budget_tokens: usize,
    file_hint: &str,
) {
    crate::json_projection::apply_multi_layout_token_budget_map(
        root_inspect,
        budget_tokens,
        file_hint,
    );
}

pub use cad_scene_ir::text_stitch::{
    collect_stitched_numeric_tokens, stitch_collinear_numeric_tokens,
};

pub(crate) fn prepare_lossless_texts_rs(mut texts: Vec<TextItem>) -> (Vec<TextItem>, usize) {
    let mut hs: Vec<f64> = texts
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-12)
        .collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    let cell = hs
        .get(hs.len() / 2)
        .copied()
        .map(|h| (h * 0.25).max(1e-9))
        .unwrap_or(1e-6);
    let mut existing_set: HashSet<(i64, i64, String)> = HashSet::with_capacity(texts.len());
    for t in &texts {
        let s = t.text.trim();
        if !s.is_empty() {
            existing_set.insert((
                (t.cx / cell).round() as i64,
                (t.cy / cell).round() as i64,
                s.to_string(),
            ));
        }
    }
    // Count derived STITCHED_TOKENs separately without mixing synthetic items into physical `inspect.texts`.
    let (_, added) = collect_stitched_numeric_tokens(&texts);
    let mut stitched_added = 0usize;
    for st in added {
        let key = (
            (st.cx / cell).round() as i64,
            (st.cy / cell).round() as i64,
            st.text,
        );
        if existing_set.insert(key) {
            stitched_added += 1;
        }
    }
    texts.sort_by(|a, b| crate::protocol::anchor_order(
        (a.x, a.y, a.handle.as_deref().unwrap_or_default()),
        (b.x, b.y, b.handle.as_deref().unwrap_or_default()),
    ));
    for t in &mut texts {
        t.x = norm_coord(t.x);
        t.y = norm_coord(t.y);
    }
    (texts, stitched_added)
}

pub(crate) fn dedup_and_stitch_texts_rs(mut texts: Vec<TextItem>) -> Vec<TextItem> {
    texts.sort_by(|a, b| {
        b.y.total_cmp(&a.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    let mut dedup_texts: Vec<TextItem> = Vec::with_capacity(texts.len());
    for it in texts {
        let dup = dedup_texts.iter().rev().take(32).any(|d| {
            let ref_h = it.height.abs().max(d.height.abs());
            let tol = if ref_h.is_finite() && ref_h > 1e-12 {
                ref_h * 0.15
            } else {
                1e-9
            };
            (it.x - d.x).abs() < tol && (it.y - d.y).abs() < tol && it.text == d.text
        });
        if !dup {
            dedup_texts.push(it);
        }
    }
    stitch_collinear_numeric_tokens(&mut dedup_texts);
    dedup_texts
}

pub(crate) fn build_text_rows_rs(texts: &[TextItem]) -> Vec<TextRowItem> {
    if texts.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<&TextItem> = texts.iter().collect();
    sorted.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));
    let mut hs: Vec<f64> = sorted
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-12)
        .collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    let med_h = hs.get(hs.len() / 2).copied().unwrap_or_else(|| {
        let (mut min_x, mut max_x, mut min_y, mut max_y) =
            (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
        for t in &sorted {
            min_x = min_x.min(t.x);
            max_x = max_x.max(t.x);
            min_y = min_y.min(t.y);
            max_y = max_y.max(t.y);
        }
        let span = (max_x - min_x).max(max_y - min_y);
        if span.is_finite() && span > 1e-12 {
            span * 0.01
        } else {
            1e-6
        }
    });
    let y_tol = (med_h * 0.65).max(1e-12);

    let mut groups: Vec<(f64, Vec<&TextItem>)> = Vec::new();
    for it in sorted {
        if let Some((gy, items)) = groups.last_mut() {
            if (*gy - it.y).abs() <= y_tol {
                items.push(it);
                continue;
            }
        }
        groups.push((it.y, vec![it]));
    }
    let mut rows = Vec::with_capacity(groups.len());
    for (gy, mut items) in groups {
        items.sort_by(|a, b| a.x.total_cmp(&b.x));
        let row_h = items
            .iter()
            .map(|t| t.height.abs())
            .filter(|h| h.is_finite() && *h > 1e-12)
            .fold(med_h, f64::max);
        let col_break_gap = (row_h * 20.0).max(med_h * 15.0).max(1e-12);

        // Split horizontal blocks across wide whitespace gaps so side-by-side frames/views never glue
        let mut start = 0usize;
        for i in 0..items.len() {
            let split_here = if i + 1 < items.len() {
                let ih = items[i].height.abs().max(med_h);
                let est_end = items[i].x + estimate_cad_text_width(&items[i].text, ih, 0.75);
                (items[i + 1].x - est_end) > col_break_gap
            } else {
                true
            };
            if split_here {
                let slice = &items[start..=i];
                let x_min = slice.first().map(|t| t.x).unwrap_or(0.0);
                let x_max = slice.last().map(|t| t.x).unwrap_or(0.0);
                let line = slice
                    .iter()
                    .map(|t| t.text.replace('\n', " "))
                    .collect::<Vec<_>>()
                    .join("  |  ");
                rows.push(TextRowItem {
                    y: norm_coord(gy),
                    x_min: norm_coord(x_min),
                    x_max: norm_coord(x_max),
                    line,
                });
                start = i + 1;
            }
        }
    }
    rows
}

pub(crate) fn extract_vertical_labels_rs(texts: &[TextItem]) -> Vec<VerticalLabelItem> {
    // Collect single-character CJK / letter texts (skip digits/punctuation noise)
    let singles: Vec<&TextItem> = texts
        .iter()
        .filter(|t| {
            let mut chars = t.text.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                ('\u{4E00}'..='\u{9FFF}').contains(&ch) || ch.is_ascii_alphabetic()
            } else {
                false
            }
        })
        .collect();
    if singles.len() < 2 {
        return Vec::new();
    }
    let mut single_hs: Vec<f64> = singles
        .iter()
        .map(|s| s.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-6)
        .collect();
    single_hs.sort_by(f64::total_cmp);
    let med_single_h = single_hs.get(single_hs.len() / 2).copied().unwrap_or(1e-4).max(1e-4);
    let mut used = vec![false; singles.len()];
    let mut out = Vec::new();

    for i in 0..singles.len() {
        if used[i] {
            continue;
        }
        let anchor = singles[i];
        let h_ref = anchor.height.abs().max(med_single_h);
        let x_tol = (h_ref * 0.85).max(1e-4);
        // Gather all unused single-char items in the same vertical column
        let mut col_idx: Vec<usize> = vec![i];
        for j in (i + 1)..singles.len() {
            if !used[j] && (singles[j].x - anchor.x).abs() <= x_tol {
                col_idx.push(j);
            }
        }
        if col_idx.len() < 2 {
            continue;
        }
        col_idx.sort_by(|&a, &b| singles[b].y.total_cmp(&singles[a].y));
        // Split column into contiguous vertical runs with consistent spacing
        let mut run: Vec<usize> = vec![col_idx[0]];
        let flush_run = |run: &[usize], used: &mut [bool], out: &mut Vec<VerticalLabelItem>| {
            if run.len() >= 2 {
                let mut label = String::new();
                let mut xmin = f64::INFINITY;
                let mut ymin = f64::INFINITY;
                let mut xmax = f64::NEG_INFINITY;
                let mut ymax = f64::NEG_INFINITY;
                let mut has_cjk = false;
                for &idx in run {
                    let it = singles[idx];
                    if it.text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)) {
                        has_cjk = true;
                    }
                    label.push_str(&it.text);
                    xmin = xmin.min(it.x);
                    ymin = ymin.min(it.y);
                    xmax = xmax.max(it.x);
                    ymax = ymax.max(it.y);
                }
                if has_cjk && run.len() >= 2 {
                    for &idx in run {
                        used[idx] = true;
                    }
                    out.push(VerticalLabelItem {
                        text: label,
                        x: norm_coord(0.5 * (xmin + xmax)),
                        y: norm_coord(0.5 * (ymin + ymax)),
                        bbox: [
                            norm_coord(xmin),
                            norm_coord(ymin),
                            norm_coord(xmax),
                            norm_coord(ymax),
                        ],
                        char_count: run.len(),
                        layer: singles[run[0]].layer.clone(),
                    });
                }
            }
        };
        for &idx in &col_idx[1..] {
            let Some(&last_idx) = run.last() else {
                break;
            };
            let prev = singles[last_idx];
            let cur = singles[idx];
            let dy = (prev.y - cur.y).abs();
            let lh = prev.height.abs().max(cur.height.abs()).max(med_single_h);
            if dy >= lh * 0.25 && dy <= lh * 4.5 {
                run.push(idx);
            } else {
                flush_run(&run, &mut used, &mut out);
                run.clear();
                run.push(idx);
            }
        }
        flush_run(&run, &mut used, &mut out);
    }
    out
}

pub(crate) struct CalloutExclusions<'a> {
    pub native_tables: &'a [NativeTableItem],
    pub grid_tables: &'a [GridTableItem],
    pub title_block: Option<&'a TitleBlockInfo>,
    pub design_notes: &'a [DesignNoteBlock],
}

/// Generic, zero-domain spatial callout clustering for vertically stacked / leader-bar annotations
/// (e.g. two-line equipment callouts split across separate TEXT/MULTILEADER entities or layers).
/// Strictly excludes table cells, title blocks, design notes, single-char vertical labels,
/// and long vertical lists/legends (>= 5 unbarred rows).
pub(crate) fn extract_callout_clusters_rs(
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    texts: &[TextItem],
    excl: &CalloutExclusions<'_>,
    rotation: Rotation2D,
) -> Vec<CalloutClusterItem> {
    if texts.len() < 2 {
        return Vec::new();
    }

    // 1. Collect horizontal leader/separator segments: (y_mid, xmin, xmax)
    let mut hsegs: Vec<(f64, f64, f64)> = Vec::new();
    let mut push_seg = |x0: f64, y0: f64, x1: f64, y1: f64| {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return;
        }
        let (rx0, ry0) = rotation.rotate_xy(x0, y0);
        let (rx1, ry1) = rotation.rotate_xy(x1, y1);
        let dx = (rx1 - rx0).abs();
        let dy = (ry1 - ry0).abs();
        if dx > 1e-4 && dy <= dx * 0.12 {
            hsegs.push((0.5 * (ry0 + ry1), rx0.min(rx1), rx0.max(rx1)));
        }
    };
    for &e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        match e {
            EntityType::Line(l) => push_seg(l.start.x, l.start.y, l.end.x, l.end.y),
            EntityType::LwPolyline(lp) if lp.vertices.len() <= 32 => {
                for w in lp.vertices.windows(2) {
                    push_seg(w[0].location.x, w[0].location.y, w[1].location.x, w[1].location.y);
                }
            }
            EntityType::Polyline2D(p) => {
                let curve = cad_kernel::entity_geom::polyline::polyline2d_curve(p);
                if curve.len() <= 32 {
                    for w in curve.windows(2) {
                        push_seg(w[0].location.x, w[0].location.y, w[1].location.x, w[1].location.y);
                    }
                }
            }
            EntityType::Leader(ld) => {
                for w in ld.vertices.windows(2) {
                    push_seg(w[0].x, w[0].y, w[1].x, w[1].y);
                }
            }
            EntityType::MultiLeader(ml) => {
                for root in &ml.context.leader_roots {
                    let ld = root.landing_distance.abs();
                    if ld > 1e-6 {
                        push_seg(
                            root.connection_point.x,
                            root.connection_point.y,
                            root.connection_point.x + root.direction.x * ld,
                            root.connection_point.y + root.direction.y * ld,
                        );
                    }
                    for line in &root.lines {
                        for w in line.points.windows(2) {
                            push_seg(w[0].x, w[0].y, w[1].x, w[1].y);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    hsegs.sort_by(|a, b| a.0.total_cmp(&b.0));

    extract_callout_clusters_from_parts(
        texts,
        &hsegs,
        excl.native_tables,
        excl.grid_tables,
        excl.title_block,
        excl.design_notes,
    )
}

pub(crate) fn extract_callout_clusters_from_parts(
    texts: &[TextItem],
    hsegs: &[(f64, f64, f64)],
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    title_block: Option<&TitleBlockInfo>,
    design_notes: &[DesignNoteBlock],
) -> Vec<CalloutClusterItem> {
    // 1. Collect exclusion boxes (tables, title block, design notes)
    let mut excl_boxes: Vec<[f64; 4]> = Vec::new();
    for nt in native_tables {
        excl_boxes.push(nt.bbox);
    }
    for gt in grid_tables {
        excl_boxes.push(gt.bbox);
    }
    if let Some(tb) = title_block {
        excl_boxes.push(tb.text_bbox());
    }
    for dn in design_notes {
        excl_boxes.push(dn.bbox);
    }

    struct Cand<'a> {
        item: &'a TextItem,
        x0: f64,
        x1: f64,
        cx: f64,
        cy: f64,
        h: f64,
    }

    let mut cands: Vec<Cand<'_>> = Vec::new();
    for t in texts {
        if !matches!(t.etype.as_str(), "TEXT" | "MTEXT" | "MULTILEADER" | "ATTRIB") {
            continue;
        }
        let trimmed = t.text.trim();
        let char_len = trimmed.chars().count();
        if char_len < 2 || char_len > 48 || trimmed.lines().count() > 2 {
            continue;
        }
        let h = t.height.abs();
        if !h.is_finite() || h <= 1e-6 {
            continue;
        }
        let cx = if t.cx.is_finite() { t.cx } else { t.x };
        let cy = if t.cy.is_finite() { t.cy } else { t.y };
        let margin = 0.5 * h;
        let excluded = excl_boxes.iter().any(|b| {
            cx >= b[0] - margin
                && cx <= b[2] + margin
                && cy >= b[1] - margin
                && cy <= b[3] + margin
        });
        if excluded {
            continue;
        }
        let est_w = estimate_cad_text_width(trimmed, h, 0.78).max(h);
        cands.push(Cand {
            item: t,
            x0: cx - 0.5 * est_w,
            x1: cx + 0.5 * est_w,
            cx,
            cy,
            h,
        });
    }
    if cands.len() < 2 {
        return Vec::new();
    }

    // Sort top-to-bottom (cy desc), then left-to-right (cx asc)
    cands.sort_by(|a, b| b.cy.total_cmp(&a.cy).then_with(|| a.cx.total_cmp(&b.cx)));

    let has_bar_between = |u: &Cand<'_>, l: &Cand<'_>, h: f64| -> bool {
        if u.item.etype == "MULTILEADER" {
            return true;
        }
        if hsegs.is_empty() {
            return false;
        }
        let y_lo = l.cy - 0.25 * h;
        let y_hi = u.cy + 0.25 * h;
        let x_lo = u.x0.min(l.x0) - h;
        let x_hi = u.x1.max(l.x1) + h;
        let start = hsegs.partition_point(|s| s.0 < y_lo);
        for &(sy, sx0, sx1) in &hsegs[start..] {
            if sy > y_hi {
                break;
            }
            let seg_len = sx1 - sx0;
            if seg_len < 1.2 * h || seg_len > 35.0 * h {
                continue;
            }
            let ov = sx1.min(x_hi) - sx0.max(x_lo);
            if ov >= 0.8 * h {
                return true;
            }
        }
        false
    };

    let n = cands.len();
    // For each upper candidate, find best single lower neighbor: (lower_idx, dy, has_bar)
    let mut best_child: Vec<Option<(usize, f64, bool)>> = vec![None; n];
    // For each lower candidate, track best single upper parent so chains never branch
    let mut best_parent: Vec<Option<(usize, f64, bool)>> = vec![None; n];

    for i in 0..n {
        let u = &cands[i];
        let max_scan_dy = 3.5 * (u.h * 1.85);
        let mut chosen: Option<(usize, f64, f64, bool)> = None; // (j, dy, dx_center, has_bar)
        for j in (i + 1)..n {
            let l = &cands[j];
            // A MULTILEADER carries its own leader arrow and starts a new callout;
            // it must never be absorbed as a lower continuation line under an upper text.
            if l.item.etype == "MULTILEADER" {
                continue;
            }
            let dy = u.cy - l.cy;
            if dy > max_scan_dy {
                break;
            }
            let h_min = u.h.min(l.h);
            let h_max = u.h.max(l.h);
            if h_max > h_min * 1.85 {
                continue;
            }
            let h = 0.5 * (u.h + l.h);
            if dy < 0.85 * h || dy > 3.25 * h {
                continue;
            }

            // Horizontal alignment / X-span overlap check
            let overlap = u.x1.min(l.x1) - u.x0.max(l.x0);
            let min_w = (u.x1 - u.x0).min(l.x1 - l.x0).max(h);
            let overlap_ok = overlap >= 0.30 * min_w;
            let left_ok = (u.item.x - l.item.x).abs() <= 1.2 * h;
            let center_ok = (u.cx - l.cx).abs() <= 1.4 * h;
            if !(overlap_ok || left_ok || center_ok) {
                continue;
            }

            let bar = has_bar_between(u, l, h);
            let max_dy = if bar { 3.25 * h } else { 1.95 * h };
            if dy > max_dy {
                continue;
            }

            let dx_c = (u.cx - l.cx).abs();
            let replace = match chosen {
                None => true,
                Some((_, c_dy, c_dx, _)) => {
                    dy < c_dy - 0.1 * h || ((dy - c_dy).abs() <= 0.1 * h && dx_c < c_dx)
                }
            };
            if replace {
                chosen = Some((j, dy, dx_c, bar));
            }
        }
        if let Some((j, dy, _, bar)) = chosen {
            // Ensure no third horizontally-overlapping candidate sits strictly between u and l
            let blocked = ((i + 1)..j).any(|k| {
                let m = &cands[k];
                let ov_u = m.x1.min(u.x1) - m.x0.max(u.x0);
                let ov_l = m.x1.min(cands[j].x1) - m.x0.max(cands[j].x0);
                ov_u > 0.0 && ov_l > 0.0
            });
            if !blocked {
                let accept_parent = match best_parent[j] {
                    None => true,
                    Some((_, p_dy, _)) => dy < p_dy,
                };
                if accept_parent {
                    if let Some((old_i, _, _)) = best_parent[j] {
                        best_child[old_i] = None;
                    }
                    best_parent[j] = Some((i, dy, bar));
                    best_child[i] = Some((j, dy, bar));
                }
            }
        }
    }

    let mut visited = vec![false; n];
    let mut out = Vec::new();
    for i in 0..n {
        if visited[i] || best_parent[i].is_some() || best_child[i].is_none() {
            continue;
        }
        let mut chain = vec![i];
        let mut cur = i;
        let mut chain_has_bar = false;
        while let Some((nxt, _, bar)) = best_child[cur] {
            if visited[nxt] || chain.len() >= 16 {
                break;
            }
            if bar {
                chain_has_bar = true;
            }
            chain.push(nxt);
            cur = nxt;
        }
        for &idx in &chain {
            visited[idx] = true;
        }
        // Reject long vertical lists/legends (>= 5 unbarred rows)
        if chain.len() < 2 || chain.len() > 4 {
            continue;
        }
        // Skip duplicate identical 2-line stacks with no leader bar
        if chain.len() == 2
            && !chain_has_bar
            && cands[chain[0]].item.text.trim() == cands[chain[1]].item.text.trim()
        {
            continue;
        }

        let mut lines = Vec::with_capacity(chain.len());
        let mut handles = Vec::new();
        let mut layers = Vec::new();
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        for &idx in &chain {
            let c = &cands[idx];
            let cleaned = c.item.text.trim().replace('\n', " ");
            lines.push(cleaned);
            if let Some(h) = &c.item.handle {
                handles.push(h.clone());
            }
            if !layers.iter().any(|l: &String| l == &c.item.layer) {
                layers.push(c.item.layer.clone());
            }
            xmin = xmin.min(c.x0);
            xmax = xmax.max(c.x1);
            ymin = ymin.min(c.cy - 0.5 * c.h);
            ymax = ymax.max(c.cy + 0.5 * c.h);
        }
        let text = lines.join(" ");
        out.push(CalloutClusterItem {
            text,
            lines,
            x: norm_coord(0.5 * (xmin + xmax)),
            y: norm_coord(0.5 * (ymin + ymax)),
            bbox: [
                norm_coord(xmin),
                norm_coord(ymin),
                norm_coord(xmax),
                norm_coord(ymax),
            ],
            handles,
            layers,
            has_leader_bar: chain_has_bar,
        });
    }
    out
}

/// Borrow a request-scoped `InspectOutput` already computed for `(path_str, layout, auto_rotate,
/// include_occluded)` within the active `with_request_snapshot` scope.
pub(crate) fn request_cached_inspect(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    include_occluded: bool,
) -> Option<Arc<InspectOutput>> {
    crate::doc_loader::request_cached_inspect_any::<InspectOutput>(
        path_str,
        crate::doc_loader::RequestInspectKey {
            layout,
            auto_rotate,
            include_occluded,
        },
    )
}

/// Record a computed `InspectOutput` in the active `with_request_snapshot` scope under both
/// the requested layout string and the exact DXF name of the tab it resolved to.
///
/// The alias uses `raw_layout`, not the decoded `active_layout`: `--layout` prefers an exact
/// DXF name, so a later `TabA` request must not reuse the result for raw `Tab%%065`.
pub(crate) fn record_request_inspect(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    include_occluded: bool,
    inspect: &Arc<InspectOutput>,
) {
    crate::doc_loader::record_request_inspect_any(
        path_str,
        crate::doc_loader::RequestInspectKey {
            layout,
            auto_rotate,
            include_occluded,
        },
        &inspect.raw_layout,
        inspect,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::context::{mat2d_to_array, EntityRow};
    use acadrust::tables::TextStyle;
    use std::collections::BTreeMap;
    use diagnostics::{
        build_other_layout_hints, compute_3d_solid_dominance, resolve_oda_fallback,
        Solid3DDominance, UnresolvedCounts,
    };

    #[test]
    fn test_doc_view_context_primary_font_priority_and_cjk_rebar_decode() {
        let mut doc = CadDocument::new();
        doc.header.code_page = "ANSI_936".to_string();

        let mut tssd = TextStyle::new("TSSD_REBAR");
        tssd.font_file = "tssdeng.shx".to_string();
        tssd.big_font_file = "hztxt.shx".to_string();
        let _ = doc.text_styles.add(tssd);

        let mut big_only = TextStyle::new("BIG_ONLY");
        big_only.font_file = String::new();
        big_only.big_font_file = "gbcbig.shx".to_string();
        let _ = doc.text_styles.add(big_only);

        let ctx = DocViewContext::new(&doc, None);
        assert_eq!(ctx.primary_decode_font("tssd_rebar"), "tssdeng.shx");
        assert_eq!(ctx.primary_decode_font("TSSD_REBAR"), "tssdeng.shx");
        assert_eq!(ctx.primary_decode_font("big_only"), "gbcbig.shx");
        assert_eq!(ctx.primary_decode_font("nonexistent"), "");

        // Primary font preserves single-byte rebar PUA glyph decoding while `$DWGCODEPAGE`
        // independently decodes CJK escapes without relying on `big_font_file`.
        let font = ctx.primary_decode_font("TSSD_REBAR");
        let decoded = ctx.decode_ctx.decode_text("%%13012@200 \\U+6881", font);
        assert!(decoded.contains("Φ(Ⅰ)"), "expected rebar decode, got: {decoded}");
        assert!(decoded.contains('梁'), "expected CJK unicode decode, got: {decoded}");
    }

    #[test]
    fn test_scene_mat2d_affine_parity_and_rotation2d() {
        let m1 = SceneMat2D {
            a: 2.0,
            b: 0.0,
            c: 0.0,
            d: -2.0,
            tx: 10.0,
            ty: 20.0,
        };
        let shift = SceneMat2D {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 3.0,
            ty: -4.0,
        };
        let composed = m1.mul(&shift);
        assert_eq!(affine_apply(composed, 1.0, 2.0), (18.0, 24.0));
        assert!((composed.scale_est() - m1.scale_est()).abs() < 1e-12);
        assert_eq!(mat2d_to_array(composed), [2.0, 0.0, 0.0, -2.0, 16.0, 28.0]);

        let id = Rotation2D::from_ucs_deg(0.5);
        assert!(!id.do_rot);
        assert_eq!(id.rotate_xy(3.0, 4.0), (3.0, 4.0));

        let r90 = Rotation2D::from_ucs_deg(90.0);
        assert!(r90.do_rot);
        let (rx, ry) = r90.rotate_xy(1.0, 0.0);
        assert!(rx.abs() < 1e-12 && (ry + 1.0).abs() < 1e-12);

        let comb = r90.combined_with_layout_rot(-std::f64::consts::FRAC_PI_2);
        assert!(comb.do_rot);
        let (cx, cy) = comb.rotate_xy(5.0, -7.0);
        assert!((cx - 5.0).abs() < 1e-12 && (cy + 7.0).abs() < 1e-12);
    }

    #[test]
    fn test_entity_row_round_trip() {
        let row = EntityRow::from_bbox(
            "1A2B".to_string(),
            "LINE".to_string(),
            "WALL".to_string(),
            7,
            (-1.5, 2.5, 10.0, 20.0),
        );
        assert_eq!(row.handle, "1A2B");
        assert_eq!(row.dxftype, "LINE");
        assert_eq!(row.layer, "WALL");
        assert_eq!(row.aci, 7);
        assert_eq!((row.xmin, row.ymin, row.xmax, row.ymax), (-1.5, 2.5, 10.0, 20.0));
        assert_eq!(
            serde_json::to_value(&row).unwrap(),
            serde_json::json!(["1A2B", "LINE", "WALL", 7, -1.5, 2.5, 10.0, 20.0])
        );
    }

    #[test]
    fn test_diagnostics_pure_helpers() {
        let non_dom = Solid3DDominance {
            solid_3d_count: 2,
            denom_3d: 20,
            dominant: false,
            reason: None,
        };
        let none = UnresolvedCounts::default();
        assert_eq!(resolve_oda_fallback(&non_dom, false, none), (false, None));
        let banners = UnresolvedCounts { proxy_banners: 4, ..none };
        assert_eq!(
            resolve_oda_fallback(&non_dom, false, banners),
            (true, Some("proxy_class_banners_filtered(4)".to_string()))
        );
        let proxies = UnresolvedCounts { unextracted_proxy: 3, ..banners };
        assert_eq!(
            resolve_oda_fallback(&non_dom, false, proxies),
            (true, Some("unextracted_proxy_entities(3)".to_string()))
        );
        let all = UnresolvedCounts { unrendered_ole: 2, unknown_entities: 5, ..proxies };
        assert_eq!(
            resolve_oda_fallback(&non_dom, true, all),
            (true, Some("ole2frame_unrendered(2)".to_string()))
        );

        let dom = Solid3DDominance {
            solid_3d_count: 10,
            denom_3d: 12,
            dominant: true,
            reason: Some("3d_solid_dominant(10/12)".to_string()),
        };
        assert_eq!(
            resolve_oda_fallback(&dom, true, all),
            (true, Some("3d_solid_dominant(10/12)".to_string()))
        );

        let doc = CadDocument::new();
        let ctx = DocViewContext::new(&doc, None);
        let mut has_3d = BTreeMap::new();
        has_3d.insert("3DSOLID".to_string(), 6);
        let dom_calc = compute_3d_solid_dominance(
            &ctx,
            "Model",
            10,
            2,
            &BTreeMap::new(),
            &mut has_3d,
        );
        assert!(dom_calc.dominant);
        assert_eq!(dom_calc.reason.as_deref(), Some("3d_solid_dominant(6/10)"));

        let layouts = vec![
            LayoutSummary {
                name: "Model".to_string(),
                raw_name: "Model".to_string(),
                entities: 100,
                annotations: 10,
                direct_texts: 4,
                direct_native_tables: 0,
                block_handle: Handle::NULL,
            },
            LayoutSummary {
                name: "Sheet1".to_string(),
                raw_name: "Sheet1".to_string(),
                entities: 25,
                annotations: 8,
                direct_texts: 3,
                direct_native_tables: 1,
                block_handle: Handle::NULL,
            },
            LayoutSummary {
                name: "Empty".to_string(),
                raw_name: "Empty".to_string(),
                entities: 0,
                annotations: 0,
                direct_texts: 0,
                direct_native_tables: 0,
                block_handle: Handle::NULL,
            },
        ];
        let (rich, other) = build_other_layout_hints(&layouts, "Model", &[]);
        assert_eq!(rich.len(), 1);
        assert_eq!(rich[0].name, "Sheet1");
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].name, "Sheet1");
        assert_eq!(other[0].texts, 3);
        assert_eq!(other[0].hint, "Re-run with --layout \"Sheet1\"");
    }

    fn hint_layout(name: &str, raw: &str, handle: u64) -> LayoutSummary {
        LayoutSummary {
            name: name.to_string(),
            raw_name: raw.to_string(),
            entities: 3,
            annotations: 0,
            direct_texts: 3,
            direct_native_tables: 0,
            block_handle: Handle::new(handle),
        }
    }

    fn titled_paper(name: &str, handle: u64, title: &str) -> PaperLayoutSummary {
        PaperLayoutSummary {
            name: name.to_string(),
            title_block: Some(TitleBlockInfo {
                attribute_bbox: None,
                source: "grid_table",
                bbox: [0.0, 0.0, 180.0, 60.0],
                company: None,
                project: None,
                drawing_title: Some(title.to_string()),
                drawing_title_candidate: None,
                drawing_no: None,
                scale: None,
                date: None,
                author: None,
                fields: BTreeMap::new(),
                fields_rejected: vec![],
                raw_rows: vec![],
                title_block_raw_cells: vec![],
                grid: vec![],
            }),
            design_notes_count: 0,
            grid_tables_count: 0,
            native_tables_count: 0,
            native_table_titles: vec![],
            title_block_budget_capped: false,
            block_handle: Handle::new(handle),
        }
    }

    #[test]
    fn other_layout_titles_follow_the_exact_tab_not_the_decoded_alias() {
        let layouts = vec![
            hint_layout("Model", "Model", 0x1F),
            hint_layout("TabA", "TabA", 0x20),
            hint_layout("TabA", "Tab%%065", 0x30),
            hint_layout("Untitled", "Untitled", 0x40),
        ];
        // Same decoded name on both summaries, listed out of tab order: only the block handle
        // can pair each title with the sheet its hint reopens.
        let papers = vec![
            titled_paper("TabA", 0x30, "SECOND SHEET"),
            titled_paper("TabA", 0x20, "FIRST SHEET"),
        ];
        let (_, other) = build_other_layout_hints(&layouts, "Model", &papers);
        let got: Vec<_> = other
            .iter()
            .map(|o| (o.name.as_str(), o.hint.as_str(), o.drawing_title.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("TabA", "Re-run with --layout \"TabA\"", Some("FIRST SHEET")),
                ("TabA", "Re-run with --layout \"Tab%%065\"", Some("SECOND SHEET")),
                ("Untitled", "Re-run with --layout \"Untitled\"", None),
            ]
        );
        // The raw name rides along only where it differs from the decoded one.
        let raw: Vec<_> = other.iter().map(|o| o.raw_name.as_deref()).collect();
        assert_eq!(raw, [None, Some("Tab%%065"), None]);
    }

    #[test]
    fn other_layout_placeholders_keep_the_exact_name_after_layouts_are_pruned() {
        // Both decode to `TabA`, and the placeholder hint names neither. `raw_name` is the only
        // thing that tells them apart once budget pruning drops `layouts[]`.
        let layouts = vec![
            hint_layout("Model", "Model", 0x1F),
            hint_layout("TabA", "Tab\u{200B}A", 0x20),
            hint_layout("TabA", "Tab%%065", 0x30),
            hint_layout("auto", "auto", 0x40),
        ];
        let (_, other) = build_other_layout_hints(&layouts, "Model", &[]);
        let got: Vec<_> = other
            .iter()
            .map(|o| (o.name.as_str(), o.raw_name.as_deref(), o.hint.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "TabA",
                    Some("Tab\u{200B}A"),
                    "Re-run with --layout \"REPLACE WITH EXACT LAYOUT NAME\"",
                ),
                ("TabA", Some("Tab%%065"), "Re-run with --layout \"Tab%%065\""),
                ("auto", Some("auto"), "Re-run with --layout all"),
            ]
        );
        let json = serde_json::to_value(&other).unwrap();
        assert_eq!(json[0]["raw_name"], "Tab\u{200B}A");
        let plain = build_other_layout_hints(&[hint_layout("Sheet", "Sheet", 0x50)], "Model", &[]);
        let plain = serde_json::to_value(&plain.1).unwrap();
        assert!(plain[0].get("raw_name").is_none(), "{plain}");
    }

    #[test]
    fn other_layout_hints_cover_selector_and_shell_sensitive_names() {
        const ALL: &str = "Re-run with --layout all";
        const MANUAL: &str = "Re-run with --layout \"REPLACE WITH EXACT LAYOUT NAME\"";
        const MANUAL_EQ: &str = "Re-run with --layout=\"REPLACE WITH EXACT LAYOUT NAME\"";
        let cases = [
            // Literal tabs named like selectors are only reachable through enumeration.
            ("auto", ALL),
            ("AUTO", ALL),
            ("All", ALL),
            ("", ALL),
            // Near misses are ordinary names.
            ("autos", "Re-run with --layout \"autos\""),
            ("-all", "Re-run with --layout=\"-all\""),
            // Shell-sensitive inside double quotes, or unprintable: leave quoting to the user.
            ("Cost$1", MANUAL),
            ("Tab`x`", MANUAL),
            ("Hi!", MANUAL),
            ("Say \"A\"", MANUAL),
            ("Tab\tB", MANUAL),
            ("Tab\u{7f}", MANUAL),
            ("-$x", MANUAL_EQ),
            // No backslash escape survives POSIX, PowerShell and cmd alike.
            ("A\\B", MANUAL),
            ("End\\", MANUAL),
            ("-C\\D", MANUAL_EQ),
            // PowerShell treats typographic double quotes as quotes.
            ("Say \u{201C}A\u{201D}", MANUAL),
            ("Low\u{201E}", MANUAL),
            // A `%` outside a DXF `%%` pair could open a cmd.exe `%VAR%` expansion.
            ("A%PATH%B", MANUAL),
            ("50%", MANUAL),
            ("Tab%%%065", MANUAL),
            // Invisible format characters (Cf) would print unseen or reorder the hint.
            ("Tab\u{200B}A", MANUAL),
            ("Join\u{200D}", MANUAL),
            ("RTL\u{202E}fdp", MANUAL),
            ("\u{FEFF}Sheet", MANUAL),
            ("Soft\u{AD}Hyphen", MANUAL),
            ("Tag\u{E0041}", MANUAL),
            ("-\u{2066}x", MANUAL_EQ),
            // Characters that are literal inside double quotes in every shell stay as they are,
            // including the `%%` control codes that tell a raw tab from its decoded alias.
            ("Room's 1", "Re-run with --layout \"Room's 1\""),
            ("图纸%%0651", "Re-run with --layout \"图纸%%0651\""),
            ("%%%%d", "Re-run with --layout \"%%%%d\""),
            ("R&D #2 (A+B)", "Re-run with --layout \"R&D #2 (A+B)\""),
            ("-%%065", "Re-run with --layout=\"-%%065\""),
            // Visible spaces outside ASCII (Zs) are not format characters.
            ("No\u{A0}Break", "Re-run with --layout \"No\u{A0}Break\""),
            ("图纸\u{3000}一", "Re-run with --layout \"图纸\u{3000}一\""),
        ];
        for (i, (raw, want)) in cases.into_iter().enumerate() {
            let layouts = vec![
                hint_layout("Model", "Model", 0x1F),
                hint_layout("decoded", raw, 0x100 + i as u64),
            ];
            let (_, other) = build_other_layout_hints(&layouts, "Model", &[]);
            assert_eq!(other.len(), 1, "{raw:?}");
            assert_eq!(other[0].name, "decoded", "{raw:?}");
            assert_eq!(other[0].hint, want, "{raw:?}");
            assert_eq!(other[0].drawing_title, None, "{raw:?}");
            // `decoded` never equals the raw name here, so the exact name always rides along.
            assert_eq!(other[0].raw_name.as_deref(), Some(raw), "{raw:?}");

            // Under its own name, `raw_name` appears only when the hint cannot spell it out.
            let same = vec![hint_layout("Model", "Model", 0x1F), hint_layout(raw, raw, 0x200)];
            let (_, same) = build_other_layout_hints(&same, "Model", &[]);
            let spelled = !raw.is_empty() && want.ends_with(&format!("\"{raw}\""));
            assert_eq!(same[0].hint, want, "{raw:?}");
            assert_eq!(same[0].raw_name.as_deref(), (!spelled).then_some(raw), "{raw:?}");
        }
    }
}

