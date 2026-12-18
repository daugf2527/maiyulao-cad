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
use crate::titleblock_tables::*;
use crate::measure_search::*;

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
    let cached = load_cad_doc_cached(path_str)?;
    inspect_doc_rs_with_opts(
        path_str,
        &cached.doc,
        cached.probe.clone(),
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

pub fn inspect_doc_rs_with_opts(
    path_str: &str,
    doc: &CadDocument,
    probe: ProbeInfo,
    layout_arg: &str,
    auto_rotate: bool,
    include_occluded: bool,
) -> Result<InspectOutput, String> {
    inspect_with_rows(path_str, doc, probe, layout_arg, auto_rotate, include_occluded, true, true)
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
    inspect_for_output_scoped(file, cached, layout, rotate, include_occluded, fields, include_entities, true)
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
    let selected = v7_bridge::parse_fields_set(fields);
    let wants = |key: &str| selected.as_ref().is_none_or(|set| set.contains(key));
    let frames = wants("frames");
    let rows = include_entities && wants("entity_rows");
    let discover_paper = single_layout && (wants("paper_layouts_summary") || wants("other_layouts"));
    let mut res = inspect_with_rows(
        file, &cached.doc, cached.probe.clone(), layout, rotate, include_occluded, rows || frames,
        discover_paper,
    )?;
    let detected = if frames && res.visible_entities > 0 {
        crate::cache_version::check_cancelled()?;
        Some(batch_frames::detect_frames_from_loaded(file, &cached.doc, &res, layout, rotate)?)
    } else { None };
    if !rows {
        res.entity_rows = Vec::new();
    }
    Ok((res, detected))
}

fn inspect_with_rows(
    path_str: &str, doc: &CadDocument, probe: ProbeInfo, layout_arg: &str,
    auto_rotate: bool, include_occluded: bool, retain_rows: bool, discover_paper: bool,
) -> Result<InspectOutput, String> {
    crate::cache_version::check_cancelled()?;
    crate::cad_trace!("inspect.extract", "retain_rows" => retain_rows);
    let _inspection = crate::memory_budget::reserve("inspect", doc.entities().count().saturating_mul(512))?;
    let path = Path::new(path_str);
    // XREFs resolve from the scene's host path under the same sandbox policy, so the texts
    // and the document identity derived from the tracked dependencies match the scene.
    let host = scene_ir::scene_host_path(path);
    let policy = fidelity_ext::current_xref_sandbox_policy(&host);
    let mut deps = fidelity_ext::XrefDependencies::default();
    let decode_ctx = decode_ctx::DocDecodeCtx::from_doc(doc, Some(path));
    let layer_states = build_layer_states(doc);
    let text_styles = build_text_style_map(doc);
    let text_style_fonts = render::build_text_style_font_map(doc);
    let xclip_index = crate::scene_ir::build_xclip_index(doc);
    let sort_index = crate::rich_ir::SortOrderIndex::build(doc);
    let anno_active_scale_name = cad_enablers::document_annotation_scale(doc).name;
    let (raw_layout, br_h, ents, layouts, layout_selection_reason) =
        resolve_active_layout_with_reason(doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let blk_bboxes = compute_block_bboxes_with_xclip(doc, &layer_states, Some(&xclip_index));

    let mut visible_entities = 0usize;
    let mut proxy_fallback_extracted_count = 0usize;
    let mut unextracted_proxy_count = 0usize;
    let mut proxy_banners_filtered = 0usize;
    let mut unexploded_acis_count = 0usize;
    let proxy_banners = crate::cad_protocol::ProxyBannerRegistry::from_doc(doc);
    let mut entity_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut layers_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut aci_counts: BTreeMap<u16, usize> = BTreeMap::new();
    let mut texts: Vec<TextItem> = Vec::new();
    let mut dims: Vec<DimItem> = Vec::new();
    let mut native_tables: Vec<NativeTableItem> = Vec::new();
    let mut has_3d: BTreeMap<String, usize> = BTreeMap::new();
    let mut warning_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut warning_samples: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(ents.len());
    let mut box_is_text: Vec<bool> = Vec::with_capacity(ents.len());
    let mut minsert_cells_truncated: usize = 0;
    let mut table_non_finite_bbox_count: usize = 0;
    let mut entity_rows: Vec<(String, String, String, u16, f64, f64, f64, f64)> =
        Vec::with_capacity(if retain_rows { ents.len() } else { 0 });
    let mut entity_rows_total = 0;
    let mut geom_anchors: Vec<GeomAnchorEntry> = Vec::with_capacity(ents.len().min(8192));
    let mut referenced_styles: HashSet<String> = HashSet::new();

    #[inline]
    fn affine_mul(lhs: [f64; 6], rhs: [f64; 6]) -> [f64; 6] {
        [
            lhs[0] * rhs[0] + lhs[1] * rhs[2],
            lhs[0] * rhs[1] + lhs[1] * rhs[3],
            lhs[2] * rhs[0] + lhs[3] * rhs[2],
            lhs[2] * rhs[1] + lhs[3] * rhs[3],
            lhs[0] * rhs[4] + lhs[1] * rhs[5] + lhs[4],
            lhs[2] * rhs[4] + lhs[3] * rhs[5] + lhs[5],
        ]
    }

    #[inline]
    fn affine_apply(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
        (m[0] * x + m[1] * y + m[4], m[2] * x + m[3] * y + m[5])
    }

    #[inline]
    fn affine_scale_est(m: [f64; 6]) -> f64 {
        0.5 * (m[0].hypot(m[2]) + m[1].hypot(m[3]))
    }

    fn style_font_name<'a>(
        text_style_fonts: &'a HashMap<String, (String, String)>,
        style: &str,
    ) -> &'a str {
        text_style_fonts
            .get(&style.to_ascii_lowercase())
            .map(|(p, b)| if !p.is_empty() { p.as_str() } else { b.as_str() })
            .unwrap_or("")
    }

    #[inline]
    fn eff_entity_layer<'a>(
        c_layer: &'a str,
        parent_layer: &'a str,
        depth: usize,
    ) -> &'a str {
        cad_kernel::effective_child_layer(c_layer, parent_layer, depth)
    }

    fn eff_entity_visible(
        e: &EntityType,
        eff_layer: &str,
        layer_states: &HashMap<String, LayerState>,
    ) -> bool {
        if e.common().invisible {
            return false;
        }
        layer_states
            .get(&eff_layer.to_ascii_lowercase())
            .map(|ls| ls.visible)
            .unwrap_or(true)
    }

    fn resolve_effective_entity_color(
        color: Color,
        eff_layer: &str,
        layer_states: &HashMap<String, LayerState>,
        parent_color: (u16, Option<[u8; 3]>),
    ) -> (u16, Option<[u8; 3]>) {
        match color {
            Color::Rgb { r, g, b } => (7, Some([r, g, b])),
            Color::ByBlock | Color::Index(0) => parent_color,
            Color::ByLayer | Color::None => crate::doc_loader::get_ascii_ci(layer_states, eff_layer)
                .map(|ls| (ls.aci, ls.true_color.map(|(r, g, b)| [r, g, b])))
                .unwrap_or((7, None)),
            Color::Index(idx) => (u16::from(idx), None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_table_entity(
        doc: &CadDocument,
        decode_ctx: &decode_ctx::DocDecodeCtx,
        e: &EntityType,
        tb: &acadrust::entities::Table,
        ly: &str,
        aci: u16,
        rgb: Option<[u8; 3]>,
        mat: [f64; 6],
        blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
        xclip_index: &crate::scene_ir::XClipIndex,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        space_tag: Option<&str>,
        out_texts: &mut Vec<TextItem>,
        out_tables: &mut Vec<NativeTableItem>,
        non_finite_table_count: &mut usize,
    ) {
        let handle_str = Some(format!("{:X}", tb.common.handle.value()));
        let raw_bb = entity_bbox_rotated_indexed(doc, e, blk_bboxes, Some(xclip_index), 1.0, 0.0, false)
            .unwrap_or((tb.insertion_point.x, tb.insertion_point.y, tb.insertion_point.x, tb.insertion_point.y));
        let bb = {
            let corners = [
                affine_apply(mat, raw_bb.0, raw_bb.1),
                affine_apply(mat, raw_bb.2, raw_bb.1),
                affine_apply(mat, raw_bb.2, raw_bb.3),
                affine_apply(mat, raw_bb.0, raw_bb.3),
            ];
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (wx, wy) in corners {
                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                xmin = xmin.min(rx);
                ymin = ymin.min(ry);
                xmax = xmax.max(rx);
                ymax = ymax.max(ry);
            }
            if is_finite_box((xmin, ymin, xmax, ymax)) {
                (xmin, ymin, xmax, ymax)
            } else {
                // Never fabricate `(0, 0, 0, 0)` for a table with non-finite coordinates (#5.16).
                *non_finite_table_count += 1;
                return;
            }
        };

        let mut cell_count = 0usize;
        let mut blk_texts: Vec<(f64, f64, String)> = Vec::new();
        if !tb.block_name.is_empty() {
            if let Some(tbr) = doc.block_records.get(&tb.block_name) {
                for &bh in &tbr.entity_handles {
                    if let Some(be) = doc.get_entity(bh) {
                        match be {
                            EntityType::MText(m) => {
                                let s = decode_ctx
                                    .strip_mtext(&m.value, "")
                                    .replace('\n', " ")
                                    .trim()
                                    .to_string();
                                if !s.is_empty() {
                                    let (wx, wy) = affine_apply(
                                        mat,
                                        tb.insertion_point.x + m.insertion_point.x,
                                        tb.insertion_point.y + m.insertion_point.y,
                                    );
                                    let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                    blk_texts.push((rx, ry, s));
                                }
                            }
                            EntityType::Text(t) => {
                                let s = decode_ctx.decode_text(&t.value, "").trim().to_string();
                                if !s.is_empty() {
                                    let (wx, wy) = affine_apply(
                                        mat,
                                        tb.insertion_point.x + t.insertion_point.x,
                                        tb.insertion_point.y + t.insertion_point.y,
                                    );
                                    let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                    blk_texts.push((rx, ry, s));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        let mut seen_cell_texts: HashSet<String> = HashSet::new();
        let n_rows_usize = tb.rows.len();
        let n_cols_usize = tb
            .rows
            .iter()
            .map(|r| r.cells.len())
            .max()
            .unwrap_or(0)
            .max(tb.columns.len());
        let mut grid_2d: Vec<Vec<String>> = vec![vec![String::new(); n_cols_usize]; n_rows_usize];
        let mut cells_meta: Vec<GridCellItem> = Vec::new();
        let merged_layout = hatch_table::MergedTableLayout::from_table_with_doc(Some(doc), tb);

        for (r_idx, row) in tb.rows.iter().enumerate() {
            for (c_idx, cell) in row.cells.iter().enumerate() {
                let ctxt = resolve_table_cell_text(doc, cell);
                if !ctxt.is_empty() {
                    cell_count += 1;
                    seen_cell_texts.insert(ctxt.clone());
                    if r_idx < n_rows_usize && c_idx < n_cols_usize {
                        grid_2d[r_idx][c_idx] = ctxt.clone();
                    }
                    let Some(layout) = &merged_layout else { continue };
                    let bounds = layout.cell_bounds(r_idx, c_idx, |x, y| {
                        let (x, y) = affine_apply(mat, x, y);
                        if do_rot { rot_xy(x, y, cos_a, sin_a) } else { (x, y) }
                    });
                    let cx = (bounds[0] + bounds[2]) * 0.5;
                    let cy = (bounds[1] + bounds[3]) * 0.5;
                    out_texts.push(TextItem {
                        x: cx,
                        y: cy,
                        cx,
                        cy,
                        text: ctxt,
                        etype: "ACAD_TABLE_CELL".to_string(),
                        layer: ly.to_string(),
                        aci,
                        rgb,
                        height: 0.0,
                        handle: handle_str.clone(),
                        visual_bbox: None,
                    });
                }
            }
        }
        if let Some(ref ml) = merged_layout {
            for r_idx in 0..n_rows_usize {
                for c_idx in 0..n_cols_usize {
                    if let Some((r0, c0, rowspan, colspan)) = ml.anchor_span(r_idx, c_idx) {
                        let txt = grid_2d[r0][c0].clone();
                        if !txt.is_empty() {
                            cells_meta.push(GridCellItem {
                                r0,
                                c0,
                                rowspan,
                                colspan,
                                text: txt.clone(),
                                area_ratio: ((rowspan * colspan) as f64)
                                    / ((n_rows_usize * n_cols_usize).max(1) as f64),
                            });
                            if rowspan > 1 || colspan > 1 {
                                let r_end = (r0 + rowspan).min(n_rows_usize);
                                let c_end = (c0 + colspan).min(n_cols_usize);
                                for row_cells in grid_2d.iter_mut().take(r_end).skip(r0) {
                                    for cell in row_cells.iter_mut().take(c_end).skip(c0) {
                                        if cell.is_empty() {
                                            *cell = txt.clone();
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            for r_idx in 0..n_rows_usize {
                for c_idx in 0..n_cols_usize {
                    let txt = &grid_2d[r_idx][c_idx];
                    if !txt.is_empty() {
                        cells_meta.push(GridCellItem {
                            r0: r_idx,
                            c0: c_idx,
                            rowspan: 1,
                            colspan: 1,
                            text: txt.clone(),
                            area_ratio: 1.0 / ((n_rows_usize * n_cols_usize).max(1) as f64),
                        });
                    }
                }
            }
        }

        // Build rows_out AFTER merged-cell inheritance so rows matches grid!
        let mut rows_out: Vec<String> = grid_2d
            .iter()
            .filter_map(|r| {
                let non_empty: Vec<&str> = r.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
                if non_empty.is_empty() {
                    None
                } else {
                    Some(
                        r.iter()
                            .map(|s| s.trim())
                            .collect::<Vec<_>>()
                            .join("  |  ")
                            .trim_end_matches(|c| c == ' ' || c == '|')
                            .trim()
                            .to_string(),
                    )
                }
            })
            .filter(|s| !s.is_empty())
            .collect();

        let mut extra_formula_vals = Vec::new();
        for (bx, by, btxt) in blk_texts {
            if !seen_cell_texts.contains(&btxt) {
                seen_cell_texts.insert(btxt.clone());
                cell_count += 1;
                out_texts.push(TextItem {
                    x: bx,
                    y: by,
                    cx: bx,
                    cy: by,
                    text: btxt.clone(),
                    etype: "ACAD_TABLE_FIELD".to_string(),
                    layer: ly.to_string(),
                    aci,
                    rgb,
                    height: 0.0,
                    handle: handle_str.clone(),
                    visual_bbox: None,
                });
                extra_formula_vals.push(btxt);
            }
        }
        for &fh in &tb.field_handles {
            let ftxt = resolve_field_object_text(doc, fh, 0).replace('\n', " ").trim().to_string();
            if !ftxt.is_empty() && !seen_cell_texts.contains(&ftxt) {
                seen_cell_texts.insert(ftxt.clone());
                cell_count += 1;
                let fcx = 0.5 * (bb.0 + bb.2);
                let fcy = 0.5 * (bb.1 + bb.3);
                out_texts.push(TextItem {
                    x: fcx,
                    y: fcy,
                    cx: fcx,
                    cy: fcy,
                    text: ftxt.clone(),
                    etype: "ACAD_TABLE_FIELD".to_string(),
                    layer: ly.to_string(),
                    aci,
                    rgb,
                    height: 0.0,
                    handle: handle_str.clone(),
                    visual_bbox: None,
                });
                extra_formula_vals.push(ftxt);
            }
        }
        if !extra_formula_vals.is_empty() {
            rows_out.push(format!("[formula_cells] {}", extra_formula_vals.join("  |  ")));
        }
        if !rows_out.is_empty() {
            let first_row_title = grid_2d.first().and_then(|r| {
                let non_empty: Vec<&str> = r.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
                if !non_empty.is_empty()
                    && non_empty.iter().all(|&s| s == non_empty[0])
                    && non_empty[0].chars().count() >= 3
                {
                    Some(non_empty[0].to_string())
                } else {
                    None
                }
            });
            out_tables.push(NativeTableItem {
                source: "acad_table",
                layer: ly.to_string(),
                table_title: first_row_title,
                bbox: [
                    norm_coord(bb.0),
                    norm_coord(bb.1),
                    norm_coord(bb.2),
                    norm_coord(bb.3),
                ],
                row_count: n_rows_usize,
                col_count: n_cols_usize,
                cell_count,
                rows: rows_out,
                grid: grid_2d,
                cells: cells_meta,
                handle: handle_str,
                space: space_tag.map(str::to_string),
            });
        }
    }

    // Recursive helper for nested INSERT text + DIMENSION + TABLE + MULTILEADER + TOLERANCE extraction
    #[allow(clippy::too_many_arguments)]
    fn collect_block_annotations(
        doc: &CadDocument,
        decode_ctx: &decode_ctx::DocDecodeCtx,
        bname: &str,
        layer_states: &HashMap<String, LayerState>,
        text_styles: &HashMap<String, (f64, f64)>,
        text_style_fonts: &HashMap<String, (String, String)>,
        blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
        xclip_index: &crate::scene_ir::XClipIndex,
        sort_index: &crate::rich_ir::SortOrderIndex<'_>,
        anno_active_scale_name: &str,
        parent_mat: [f64; 6],
        parent_layer: &str,
        parent_color: (u16, Option<[u8; 3]>),
        clips: &[crate::scene_ir::ActiveClip],
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        depth: usize,
        stack: &mut Vec<String>,
        space_tag: Option<&str>,
        referenced_styles: &mut HashSet<String>,
        out_texts: &mut Vec<TextItem>,
        out_dims: &mut Vec<DimItem>,
        out_tables: &mut Vec<NativeTableItem>,
        out_anchors: &mut Option<&mut Vec<GeomAnchorEntry>>,
        proxy_banners: &crate::cad_protocol::ProxyBannerRegistry,
        proxy_banners_filtered: &mut usize,
        minsert_cells_truncated: &mut usize,
        table_non_finite_bbox_count: &mut usize,
        visit_budget: &mut usize,
    ) {
        if *visit_budget == 0 || bname.is_empty() {
            return;
        }
        *visit_budget -= 1;
        let Some(br) = cad_kernel::resolve_block_record(doc, bname) else {
            return;
        };
        let sc = affine_scale_est(parent_mat);
        let in_clip = |wx: f64, wy: f64| -> bool {
            clips.iter().all(|clip| clip.passes(wx, wy))
        };
        stack.push(bname.to_string());
        for &h in sort_index.handle_view(br.handle, &br.entity_handles).iter() {
            if crate::mcp_stdio::request_cancelled() {
                break;
            }
            let Some(be) = doc.get_entity(h) else {
                continue;
            };
            let eff_ly = eff_entity_layer(&be.common().layer, parent_layer, depth);
            if !eff_entity_visible(be, eff_ly, layer_states) {
                continue;
            }
            let Some((anno_dx, anno_dy)) =
                crate::scene_ir::evaluate_entity_annotative_shift(doc, be, anno_active_scale_name)
            else {
                continue;
            };
            let parent_mat = if anno_dx != 0.0 || anno_dy != 0.0 {
                affine_mul(parent_mat, [1.0, 0.0, 0.0, 1.0, anno_dx, anno_dy])
            } else {
                parent_mat
            };
            let ly = eff_ly.to_string();
            let (aci, rgb) =
                resolve_effective_entity_color(be.common().color, eff_ly, layer_states, parent_color);
            let h_hex = Some(format!("{:X}", be.common().handle.value()));
            match be {
                EntityType::Text(t) => {
                    referenced_styles.insert(t.style.to_ascii_lowercase());
                    let sfont = style_font_name(text_style_fonts, &t.style);
                    let txt = decode_ctx
                        .resolve_entity_field_text(doc, t.common.xdictionary_handle, sfont)
                        .unwrap_or_else(|| decode_ctx.decode_text(&t.value, sfont))
                        .trim()
                        .to_string();
                    if !txt.is_empty() {
                        let (ox, oy) = text_anchor_ocs(t);
                        let (wx, wy) = affine_apply(parent_mat, ox, oy);
                        if !in_clip(wx, wy) {
                            continue;
                        }
                        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                        let (cox, coy) = text_entity_visual_center_ocs(t, &txt, text_styles);
                        let (cwx, cwy) = affine_apply(parent_mat, cox, coy);
                        let (rcx, rcy) = if do_rot { rot_xy(cwx, cwy, cos_a, sin_a) } else { (cwx, cwy) };
                        let vb = visual_corners_aabb_xf(
                            text_visual_corners_2d(t, decode_ctx),
                            Some(parent_mat),
                            do_rot,
                            cos_a,
                            sin_a,
                        );
                        out_texts.push(TextItem {
                            x: rx,
                            y: ry,
                            cx: rcx,
                            cy: rcy,
                            text: txt,
                            etype: "TEXT".to_string(),
                            layer: ly,
                            aci,
                            rgb,
                            height: norm_coord(t.height * sc),
                            handle: h_hex,
                            visual_bbox: vb,
                        });
                    }
                }
                EntityType::MText(m) => {
                    referenced_styles.insert(m.style.to_ascii_lowercase());
                    let sfont = style_font_name(text_style_fonts, &m.style);
                    let txt = decode_ctx
                        .resolve_entity_field_text(doc, m.common.xdictionary_handle, sfont)
                        .unwrap_or_else(|| decode_ctx.strip_mtext(&m.value, sfont));
                    if !txt.is_empty() {
                        let (wx, wy) = affine_apply(parent_mat, m.insertion_point.x, m.insertion_point.y);
                        if !in_clip(wx, wy) {
                            continue;
                        }
                        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                        let (cox, coy) = mtext_entity_visual_center_wcs(m, &txt, text_styles);
                        let (cwx, cwy) = affine_apply(parent_mat, cox, coy);
                        let (rcx, rcy) = if do_rot { rot_xy(cwx, cwy, cos_a, sin_a) } else { (cwx, cwy) };
                        let vb = visual_corners_aabb_xf(
                            mtext_visual_corners_2d(m, decode_ctx),
                            Some(parent_mat),
                            do_rot,
                            cos_a,
                            sin_a,
                        );
                        out_texts.push(TextItem {
                            x: rx,
                            y: ry,
                            cx: rcx,
                            cy: rcy,
                            text: txt,
                            etype: "MTEXT".to_string(),
                            layer: ly,
                            aci,
                            rgb,
                            height: norm_coord(m.height * sc),
                            handle: h_hex,
                            visual_bbox: vb,
                        });
                    }
                }
                EntityType::AttributeEntity(att) => {
                    if !att.flags.invisible {
                        referenced_styles.insert(att.text_style.to_ascii_lowercase());
                        let txt = decode_ctx.extract_attrib_text(
                            doc,
                            att,
                            style_font_name(text_style_fonts, &att.text_style),
                        );
                        if !txt.is_empty() {
                            let (ox, oy) = attrib_anchor_xy(att);
                            let (wx, wy) = affine_apply(parent_mat, ox, oy);
                            if in_clip(wx, wy) {
                                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                let vb = visual_corners_aabb_xf(
                                    attrib_visual_corners_2d(att, decode_ctx),
                                    Some(parent_mat),
                                    do_rot,
                                    cos_a,
                                    sin_a,
                                );
                                out_texts.push(TextItem {
                                    x: rx,
                                    y: ry,
                                    cx: rx,
                                    cy: ry,
                                    text: txt,
                                    etype: "ATTRIB".to_string(),
                                    layer: ly,
                                    aci,
                                    rgb,
                                    height: norm_coord(att.height * sc),
                                    handle: h_hex,
                                    visual_bbox: vb,
                                });
                            }
                        }
                    }
                }
                EntityType::AttributeDefinition(attdef) => {
                    // AutoCAD protocol: constant ATTDEF inside a block definition (depth > 0) renders
                    // once per INSERT (no companion ATTRIB entity is emitted by AutoCAD for constant attributes).
                    if depth > 0 && attdef.flags.constant && !attdef.flags.invisible {
                        referenced_styles.insert(attdef.text_style.to_ascii_lowercase());
                        let txt = decode_ctx.extract_attdef_text(
                            doc,
                            attdef,
                            style_font_name(text_style_fonts, &attdef.text_style),
                            &attdef.default_value,
                        );
                        if !txt.is_empty() {
                            let (ox, oy) = ocs_xy(
                                attdef.normal.z,
                                attdef.insertion_point.x,
                                attdef.insertion_point.y,
                            );
                            let (wx, wy) = affine_apply(parent_mat, ox, oy);
                            if in_clip(wx, wy) {
                                let (rx, ry) =
                                    if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                let h_w = (attdef.height * sc).abs();
                                let est_w = estimate_cad_text_width(
                                    &txt,
                                    h_w.max(1e-4),
                                    attdef.width_factor.abs().max(0.1),
                                );
                                let vb = Some([rx, ry, rx + est_w.max(h_w * 0.5), ry + h_w.max(1e-4)]);
                                out_texts.push(TextItem {
                                    x: rx,
                                    y: ry,
                                    cx: rx + 0.5 * est_w,
                                    cy: ry + 0.5 * h_w,
                                    text: txt,
                                    etype: "ATTRIB".to_string(),
                                    layer: ly,
                                    aci,
                                    rgb,
                                    height: norm_coord(attdef.height * sc),
                                    handle: h_hex,
                                    visual_bbox: vb,
                                });
                            }
                        }
                    }
                }
                EntityType::MultiLeader(ml) => {
                    if matches!(ml.content_type, acadrust::entities::LeaderContentType::Block) {
                        continue;
                    }
                    let txt = decode_ctx.strip_mtext(&ml.context.text_string, "");
                    if !txt.is_empty() {
                        let pt = ml.context.text_location;
                        let (wx, wy) = affine_apply(parent_mat, pt.x, pt.y);
                        if in_clip(wx, wy) {
                            let h_w = ml.context.text_height.abs() * sc;
                            let est_w = estimate_cad_text_width(&txt, h_w.max(1e-3), 0.78);
                            let left_dir = ml.context.leader_roots.iter().any(|r| r.direction.x < -0.5);
                            let right_dir = ml.context.leader_roots.iter().any(|r| r.direction.x > 0.5);
                            let cx_ocs = if left_dir && !right_dir {
                                pt.x - 0.5 * est_w / sc.max(1e-9)
                            } else {
                                pt.x + 0.5 * est_w / sc.max(1e-9)
                            };
                            let (cwx, cwy) = affine_apply(parent_mat, cx_ocs, pt.y);
                            let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                            let (rcx, rcy) = if do_rot { rot_xy(cwx, cwy, cos_a, sin_a) } else { (cwx, cwy) };
                            out_texts.push(TextItem {
                                x: rx,
                                y: ry,
                                cx: rcx,
                                cy: rcy,
                                text: txt,
                                etype: "MULTILEADER".to_string(),
                                layer: ly,
                                aci,
                                rgb,
                                height: norm_coord(ml.context.text_height * sc),
                                handle: h_hex,
                                visual_bbox: None,
                            });
                        }
                    }
                }
                EntityType::Tolerance(tol) => {
                    let txt = crate::protocol::tolerance_display(&decode_ctx, &tol.text);
                    if !txt.is_empty() {
                        let (wx, wy) = affine_apply(parent_mat, tol.insertion_point.x, tol.insertion_point.y);
                        if in_clip(wx, wy) {
                            let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                            out_texts.push(TextItem {
                                x: rx,
                                y: ry,
                                cx: rx,
                                cy: ry,
                                text: txt,
                                etype: "TOLERANCE".to_string(),
                                layer: ly,
                                aci,
                                rgb,
                                height: 0.0,
                                handle: h_hex,
                                visual_bbox: None,
                            });
                        }
                    }
                }
                EntityType::Table(tb) => {
                    extract_table_entity(
                        doc,
                        decode_ctx,
                        be,
                        tb,
                        &ly,
                        aci,
                        rgb,
                        parent_mat,
                        blk_bboxes,
                        xclip_index,
                        do_rot,
                        cos_a,
                        sin_a,
                        space_tag,
                        out_texts,
                        out_tables,
                        table_non_finite_bbox_count,
                    );
                }
                EntityType::Dimension(d) => {
                    let base = d.base();
                    if let Some((mw_x, mw_y)) = crate::dimension_text_middle_wcs(base) {
                        let (wx, wy) = affine_apply(parent_mat, mw_x, mw_y);
                        if in_clip(wx, wy) {
                            if let Some(item) = build_dim_item_rs(
                                doc,
                                d,
                                parent_mat,
                                sc,
                                do_rot,
                                cos_a,
                                sin_a,
                                ly,
                                aci,
                                h_hex,
                            ) {
                                out_dims.push(item);
                            }
                        }
                    }
                }
                EntityType::Line(_)
                | EntityType::LwPolyline(_)
                | EntityType::Polyline2D(_)
                | EntityType::Circle(_)
                | EntityType::Arc(_) => {
                    if let Some(ref mut anchors_vec) = *out_anchors {
                        if let Some(ref h) = h_hex {
                            push_geom_anchors_for_entity(
                                be,
                                h,
                                &ly,
                                parent_mat,
                                do_rot,
                                cos_a,
                                sin_a,
                                anchors_vec,
                            );
                        }
                    }
                }
                other if cad_kernel::is_insert(other) => {
                    let sub = cad_kernel::as_insert(other).unwrap();
                    for att in &sub.attributes {
                        if att.flags.invisible || att.common.invisible {
                            continue;
                        }
                        let att_ly = eff_entity_layer(&att.common.layer, &ly, depth + 1);
                        if !eff_entity_visible(be, att_ly, layer_states) {
                            continue;
                        }
                        referenced_styles.insert(att.text_style.to_ascii_lowercase());
                        let txt = decode_ctx.extract_attrib_text(
                            doc,
                            att,
                            style_font_name(text_style_fonts, &att.text_style),
                        );
                        if !txt.is_empty() {
                            let (ox, oy) = attrib_anchor_xy(att);
                            let (wx, wy) = affine_apply(parent_mat, ox, oy);
                            if in_clip(wx, wy) {
                                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                let att_h = if !att.common.handle.is_null() {
                                    Some(format!("{:X}", att.common.handle.value()))
                                } else {
                                    h_hex.clone()
                                };
                                let vb = visual_corners_aabb_xf(
                                    attrib_visual_corners_2d(att, decode_ctx),
                                    Some(parent_mat),
                                    do_rot,
                                    cos_a,
                                    sin_a,
                                );
                                let (att_aci, att_rgb) = resolve_effective_entity_color(
                                    att.common.color,
                                    att_ly,
                                    layer_states,
                                    (aci, rgb),
                                );
                                out_texts.push(TextItem {
                                    x: rx,
                                    y: ry,
                                    cx: rx,
                                    cy: ry,
                                    text: txt,
                                    etype: "ATTRIB".to_string(),
                                    layer: att_ly.to_string(),
                                    aci: att_aci,
                                    rgb: att_rgb,
                                    height: norm_coord(att.height * sc),
                                    handle: att_h,
                                    visual_bbox: vb,
                                });
                            }
                        }
                    }
                    let sub_bp = cad_kernel::block_base_point(doc, &sub.block_name);
                    let local_clip = xclip_index.get(sub);
                    let mut next_clips = clips.to_vec();
                    let max_cells = (cad_kernel::MAX_MINSERT_DIM as usize)
                        * (cad_kernel::MAX_MINSERT_DIM as usize);
                    let (cells, truncated) = cad_kernel::expand_insert_cells_se3_capped(
                        sub,
                        sub_bp,
                        None,
                        cad_kernel::MAX_MINSERT_DIM,
                        max_cells,
                    );
                    if truncated {
                        *minsert_cells_truncated += 1;
                    }
                    if cad_kernel::check_block_expand(depth, &sub.block_name, stack)
                        != cad_kernel::BlockExpandGuard::Allow
                    {
                        continue;
                    }
                    for cell in cells {
                        let next_mat = affine_mul(parent_mat, cell.mat2d());
                        if let Some(clip) = local_clip {
                            next_clips.truncate(clips.len());
                            next_clips.push(crate::scene_ir::ActiveClip::new(
                                clip.placed(|x, y| affine_apply(next_mat, x, y)), clip.inverted,
                            ));
                        }
                        collect_block_annotations(
                            doc,
                            decode_ctx,
                            &sub.block_name,
                            layer_states,
                            text_styles,
                            text_style_fonts,
                            blk_bboxes,
                            xclip_index,
                            sort_index,
                            anno_active_scale_name,
                            next_mat,
                            &ly,
                            (aci, rgb),
                            &next_clips,
                            do_rot,
                            cos_a,
                            sin_a,
                            depth + 1,
                            stack,
                            space_tag,
                            referenced_styles,
                            out_texts,
                            out_dims,
                            out_tables,
                            out_anchors,
                            proxy_banners,
                            proxy_banners_filtered,
                            minsert_cells_truncated,
                            table_non_finite_bbox_count,
                            visit_budget,
                        );
                    }
                }
                EntityType::Unknown(_) | EntityType::Extended(_) => {
                    let decoded_tarch = crate::protocol::decode_single_tarch_dxf_entity_scaled(be, doc.header.dim_scale);
                    if let Some(dec) = decoded_tarch.as_ref() {
                        if matches!(dec.kind, crate::protocol::TarchEntityKind::Text) {
                            if let (Some(center), Some(txt), Some(height)) =
                                (dec.center, dec.label.as_ref(), dec.height)
                            {
                                let txt = txt.trim().to_string();
                                if !txt.is_empty() && height.is_finite() && height > 0.0 {
                                    let (wx, wy) = affine_apply(parent_mat, center[0], center[1]);
                                    if wx.is_finite() && wy.is_finite() && in_clip(wx, wy) {
                                        let (rx, ry) = if do_rot {
                                            rot_xy(wx, wy, cos_a, sin_a)
                                        } else {
                                            (wx, wy)
                                        };
                                        let world_h = height * sc;
                                        let est_w = estimate_cad_text_width(
                                            &txt,
                                            world_h.abs().max(1e-3),
                                            0.85,
                                        );
                                        out_texts.push(TextItem {
                                            x: rx,
                                            y: ry,
                                            cx: rx + 0.5 * est_w,
                                            cy: ry,
                                            text: txt,
                                            etype: dec.dxf_class.clone(),
                                            layer: ly.clone(),
                                            aci,
                                            rgb,
                                            height: norm_coord(world_h),
                                            handle: h_hex.clone(),
                                            visual_bbox: None,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    if decoded_tarch.is_none() {
                        if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback_with_ctx(be, decode_ctx) {
                            if !pf.is_placeholder {
                                let p_etype = proxy_text_etype(&pf.class_name);
                                for (tx, ty, th, raw_txt) in pf.texts {
                                    let txt = decode_ctx.strip_mtext(&raw_txt, "");
                                    if txt.is_empty() {
                                        continue;
                                    }
                                    if proxy_banners.is_proxy_banner(&txt, &pf.class_name) {
                                        *proxy_banners_filtered += 1;
                                        continue;
                                    }
                                    let (wx, wy) = affine_apply(parent_mat, tx, ty);
                                    if !wx.is_finite() || !wy.is_finite() || !in_clip(wx, wy) {
                                        continue;
                                    }
                                    let (rx, ry) = if do_rot {
                                        rot_xy(wx, wy, cos_a, sin_a)
                                    } else {
                                        (wx, wy)
                                    };
                                    out_texts.push(TextItem {
                                        x: rx,
                                        y: ry,
                                        cx: rx,
                                        cy: ry,
                                        text: txt,
                                        etype: p_etype.to_string(),
                                        layer: ly.clone(),
                                        aci,
                                        rgb,
                                        height: norm_coord((th * sc).abs()),
                                        handle: h_hex.clone(),
                                        visual_bbox: None,
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        stack.pop();
    }

    let mut blk_stack: Vec<String> = Vec::new();
    let mut blk_visit_budget: usize = crate::DEFAULT_MAX_EXPANDED_ENTITIES as usize;
    let mut spline_error_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let ordered_ents = sort_index.entity_view(br_h, ents.as_slice().into());
    for &e in ordered_ents.iter() {
        crate::cache_version::check_cancelled()?;
        // AutoCAD protocol (`V6-06`): turning OFF/freezing a PaperSpace VIEWPORT's layer hides
        // ONLY the viewport frame border — ModelSpace contents projected through the viewport
        // MUST still be extracted, matching `scene_ir.rs` and `rich_ir/normalize.rs`!
        if !raw_layout.eq_ignore_ascii_case("Model") {
            if let EntityType::Viewport(vp) = e {
                if crate::render::is_renderable_ps_viewport(vp) {
                    let vp_frozen = crate::scene_ir::build_vp_frozen_set(doc, vp);
                    let mut vp_layer_states = layer_states.clone();
                    for fz in &vp_frozen {
                        vp_layer_states
                            .entry(fz.clone())
                            .and_modify(|ls| ls.visible = false)
                            .or_insert(LayerState {
                                visible: false,
                                frozen: true,
                                off: false,
                                plottable: true,
                                aci: 7,
                                true_color: None,
                                linetype: String::new(),
                                lineweight_mm: None,
                                transparency_alpha: 255,
                                handle: Handle::NULL,
                                canonical_name: fz.clone(),
                            });
                    }
                    let m = crate::scene_ir::viewport_model_to_paper_mat(vp);
                    let vp_mat = [m.a, m.b, m.c, m.d, m.tx, m.ty];
                    let rect_poly = vec![
                        [vp.center.x - 0.5 * vp.width, vp.center.y - 0.5 * vp.height],
                        [vp.center.x + 0.5 * vp.width, vp.center.y - 0.5 * vp.height],
                        [vp.center.x + 0.5 * vp.width, vp.center.y + 0.5 * vp.height],
                        [vp.center.x - 0.5 * vp.width, vp.center.y + 0.5 * vp.height],
                    ];
                    let mut vp_clips = vec![crate::scene_ir::ActiveClip::new(rect_poly, false)];
                    if let Some(poly) = crate::scene_ir::extract_vp_clip_polygon_paper(doc, vp) {
                        if poly.len() >= 3 {
                            vp_clips.push(crate::scene_ir::ActiveClip::new(poly, false));
                        }
                    }
                    let vp_tag = format!("{raw_layout}:VP{}", vp.id);
                    collect_block_annotations(
                        doc,
                        &decode_ctx,
                        "*Model_Space",
                        &vp_layer_states,
                        &text_styles,
                        &text_style_fonts,
                        &blk_bboxes,
                        &xclip_index,
                        &sort_index,
                        anno_active_scale_name.as_str(),
                        vp_mat,
                        "",
                        (7, None),
                        &vp_clips,
                        do_rot,
                        cos_a,
                        sin_a,
                        0,
                        &mut blk_stack,
                        Some(&vp_tag),
                        &mut referenced_styles,
                        &mut texts,
                        &mut dims,
                        &mut native_tables,
                        &mut None,
                        &proxy_banners,
                        &mut proxy_banners_filtered,
                        &mut minsert_cells_truncated,
                        &mut table_non_finite_bbox_count,
                        &mut blk_visit_budget,
                    );
                }
            }
        }
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        let Some(anno_mat) = crate::scene_ir::evaluate_entity_annotative_mat2d(
            doc,
            e,
            anno_active_scale_name.as_str(),
        ) else {
            continue;
        };
        let has_anno_xf = !anno_mat.is_identity();
        let anno_m6: Option<[f64; 6]> = has_anno_xf
            .then_some([anno_mat.a, anno_mat.b, anno_mat.c, anno_mat.d, anno_mat.tx, anno_mat.ty]);
        visible_entities += 1;
        let dt = dxftype_name(e);
        let ly = e.common().layer.clone();
        let (aci, rgb) =
            resolve_effective_entity_color(e.common().color, &ly, &layer_states, (7, None));
        let h_hex_str = format!("{:X}", e.common().handle.value());
        *entity_types.entry(dt.to_string()).or_insert(0) += 1;
        *layers_counts.entry(ly.clone()).or_insert(0) += 1;
        *aci_counts.entry(aci).or_insert(0) += 1;

        if let Some(eb) = annotated_entity_bbox(doc, e, &blk_bboxes, &xclip_index, &anno_mat, cos_a, sin_a, do_rot) {
            boxes.push(eb);
            box_is_text.push(crate::geometry_core::is_text_like_entity(e));
            entity_rows_total += 1;
            if retain_rows {
                entity_rows.push((h_hex_str.clone(), dt.to_string(), ly.clone(), aci, eb.0, eb.1, eb.2, eb.3));
            }
        } else if let EntityType::Spline(sp) = e {
            if let Err(err_code) = crate::curves::trace_spline(sp, |p| p) {
                *spline_error_counts.entry(err_code).or_insert(0) += 1;
            }
        }

        match e {
            EntityType::Text(t) => {
                referenced_styles.insert(t.style.to_ascii_lowercase());
                let sfont = style_font_name(&text_style_fonts, &t.style);
                let txt = decode_ctx
                    .resolve_entity_field_text(doc, t.common.xdictionary_handle, sfont)
                    .unwrap_or_else(|| decode_ctx.decode_text(&t.value, sfont))
                    .trim()
                    .to_string();
                if !txt.is_empty() {
                    let (raw_ox, raw_oy) = text_anchor_ocs(t);
                    let (ox, oy) = if has_anno_xf { anno_mat.apply(raw_ox, raw_oy) } else { (raw_ox, raw_oy) };
                    let (rx, ry) = if do_rot { rot_xy(ox, oy, cos_a, sin_a) } else { (ox, oy) };
                    let (raw_cox, raw_coy) = text_entity_visual_center_ocs(t, &txt, &text_styles);
                    let (cox, coy) = if has_anno_xf { anno_mat.apply(raw_cox, raw_coy) } else { (raw_cox, raw_coy) };
                    let (rcx, rcy) = if do_rot { rot_xy(cox, coy, cos_a, sin_a) } else { (cox, coy) };
                    let vb = visual_corners_aabb_xf(
                        text_visual_corners_2d(t, &decode_ctx),
                        anno_m6,
                        do_rot,
                        cos_a,
                        sin_a,
                    );
                    let eff_h = if has_anno_xf { t.height * anno_mat.scale_est() } else { t.height };
                    texts.push(TextItem {
                        x: rx,
                        y: ry,
                        cx: rcx,
                        cy: rcy,
                        text: txt,
                        etype: "TEXT".to_string(),
                        layer: ly,
                        aci,
                        rgb,
                        height: norm_coord(eff_h),
                        handle: Some(h_hex_str),
                        visual_bbox: vb,
                    });
                }
            }
            EntityType::MText(m) => {
                referenced_styles.insert(m.style.to_ascii_lowercase());
                let sfont = style_font_name(&text_style_fonts, &m.style);
                let txt = decode_ctx
                    .resolve_entity_field_text(doc, m.common.xdictionary_handle, sfont)
                    .unwrap_or_else(|| decode_ctx.strip_mtext(&m.value, sfont));
                if !txt.is_empty() {
                    let (ox, oy) = if has_anno_xf {
                        anno_mat.apply(m.insertion_point.x, m.insertion_point.y)
                    } else {
                        (m.insertion_point.x, m.insertion_point.y)
                    };
                    let (rx, ry) = if do_rot { rot_xy(ox, oy, cos_a, sin_a) } else { (ox, oy) };
                    let (raw_cox, raw_coy) = mtext_entity_visual_center_wcs(m, &txt, &text_styles);
                    let (cox, coy) = if has_anno_xf { anno_mat.apply(raw_cox, raw_coy) } else { (raw_cox, raw_coy) };
                    let (rcx, rcy) = if do_rot { rot_xy(cox, coy, cos_a, sin_a) } else { (cox, coy) };
                    let vb = visual_corners_aabb_xf(
                        mtext_visual_corners_2d(m, &decode_ctx),
                        anno_m6,
                        do_rot,
                        cos_a,
                        sin_a,
                    );
                    let eff_h = if has_anno_xf { m.height * anno_mat.scale_est() } else { m.height };
                    texts.push(TextItem {
                        x: rx,
                        y: ry,
                        cx: rcx,
                        cy: rcy,
                        text: txt,
                        etype: "MTEXT".to_string(),
                        layer: ly,
                        aci,
                        rgb,
                        height: norm_coord(eff_h),
                        handle: Some(h_hex_str),
                        visual_bbox: vb,
                    });
                }
            }
            EntityType::MultiLeader(ml) => {
                if !matches!(ml.content_type, acadrust::entities::LeaderContentType::Block) {
                    let txt = decode_ctx.strip_mtext(&ml.context.text_string, "");
                    if !txt.is_empty() {
                        let pt = ml.context.text_location;
                        let est_w = estimate_cad_text_width(&txt, ml.context.text_height.abs().max(1e-3), 0.78);
                        let left_dir = ml.context.leader_roots.iter().any(|r| r.direction.x < -0.5);
                        let right_dir = ml.context.leader_roots.iter().any(|r| r.direction.x > 0.5);
                        let cx_ocs = if left_dir && !right_dir {
                            pt.x - 0.5 * est_w
                        } else {
                            pt.x + 0.5 * est_w
                        };
                        let (rx, ry) = if do_rot { rot_xy(pt.x, pt.y, cos_a, sin_a) } else { (pt.x, pt.y) };
                        let (rcx, rcy) = if do_rot { rot_xy(cx_ocs, pt.y, cos_a, sin_a) } else { (cx_ocs, pt.y) };
                        texts.push(TextItem {
                            x: rx,
                            y: ry,
                            cx: rcx,
                            cy: rcy,
                            text: txt,
                            etype: "MULTILEADER".to_string(),
                            layer: ly,
                            aci,
                            rgb,
                            height: norm_coord(ml.context.text_height),
                            handle: Some(h_hex_str),
                            visual_bbox: None,
                        });
                    }
                }
            }
            EntityType::Line(_)
            | EntityType::LwPolyline(_)
            | EntityType::Polyline2D(_)
            | EntityType::Circle(_)
            | EntityType::Arc(_) => {
                push_geom_anchors_for_entity(
                    e,
                    &h_hex_str,
                    &ly,
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    do_rot,
                    cos_a,
                    sin_a,
                    &mut geom_anchors,
                );
            }
            EntityType::Dimension(d) => {
                if let Some(item) = build_dim_item_rs(
                    doc,
                    d,
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    1.0,
                    do_rot,
                    cos_a,
                    sin_a,
                    ly,
                    aci,
                    Some(h_hex_str),
                ) {
                    dims.push(item);
                }
            }
            EntityType::Table(tb) => {
                extract_table_entity(
                    doc,
                    &decode_ctx,
                    e,
                    tb,
                    &ly,
                    aci,
                    rgb,
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    &blk_bboxes,
                    &xclip_index,
                    do_rot,
                    cos_a,
                    sin_a,
                    None,
                    &mut texts,
                    &mut native_tables,
                    &mut table_non_finite_bbox_count,
                );
            }
            EntityType::Tolerance(tol) => {
                let txt = crate::protocol::tolerance_display(&decode_ctx, &tol.text);
                if !txt.is_empty() {
                    let (rx, ry) = if do_rot {
                        rot_xy(tol.insertion_point.x, tol.insertion_point.y, cos_a, sin_a)
                    } else {
                        (tol.insertion_point.x, tol.insertion_point.y)
                    };
                    texts.push(TextItem {
                        x: rx,
                        y: ry,
                        cx: rx,
                        cy: ry,
                        text: txt,
                        etype: "TOLERANCE".to_string(),
                        layer: ly,
                        aci,
                        rgb,
                        height: 0.0,
                        handle: Some(h_hex_str),
                        visual_bbox: None,
                    });
                }
            }
            EntityType::AttributeDefinition(attdef) => {
                // Uninstantiated ATTDEF templates are NOT physical drawing text; keep font style
                // tracking only (still queryable explicitly via `query --type ATTDEF`).
                if !attdef.flags.invisible {
                    referenced_styles.insert(attdef.text_style.to_ascii_lowercase());
                }
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                for att in &ins.attributes {
                    let att_ly = eff_entity_layer(&att.common.layer, &ins.common.layer, 1);
                    if att.flags.invisible || att.common.invisible || !eff_entity_visible(other, att_ly, &layer_states) {
                        continue;
                    }
                    referenced_styles.insert(att.text_style.to_ascii_lowercase());
                    let txt = decode_ctx.extract_attrib_text(
                        doc,
                        att,
                        style_font_name(&text_style_fonts, &att.text_style),
                    );
                    if !txt.is_empty() {
                        let (ox, oy) = attrib_anchor_xy(att);
                        let (rx, ry) = if do_rot { rot_xy(ox, oy, cos_a, sin_a) } else { (ox, oy) };
                        let att_h = if !att.common.handle.is_null() {
                            format!("{:X}", att.common.handle.value())
                        } else {
                            h_hex_str.clone()
                        };
                        let vb = visual_corners_aabb_xf(
                            attrib_visual_corners_2d(att, &decode_ctx),
                            None,
                            do_rot,
                            cos_a,
                            sin_a,
                        );
                        let (att_aci, att_rgb) = resolve_effective_entity_color(
                            att.common.color,
                            att_ly,
                            &layer_states,
                            (aci, rgb),
                        );
                        texts.push(TextItem {
                            x: rx,
                            y: ry,
                            cx: rx,
                            cy: ry,
                            text: txt,
                            etype: "ATTRIB".to_string(),
                            layer: att_ly.to_owned(),
                            aci: att_aci,
                            rgb: att_rgb,
                            height: norm_coord(att.height),
                            handle: Some(att_h),
                            visual_bbox: vb,
                        });
                    }
                }
                let bp = cad_kernel::block_base_point(doc, &ins.block_name);
                let local_clip = xclip_index.get(ins);
                let max_cells = (cad_kernel::MAX_MINSERT_DIM as usize)
                    * (cad_kernel::MAX_MINSERT_DIM as usize);
                let (cells, truncated) = cad_kernel::expand_insert_cells_se3_capped(
                    ins,
                    bp,
                    None,
                    cad_kernel::MAX_MINSERT_DIM,
                    max_cells,
                );
                if truncated {
                    minsert_cells_truncated += 1;
                }
                if cad_kernel::check_block_expand(0, &ins.block_name, &blk_stack)
                    != cad_kernel::BlockExpandGuard::Allow
                {
                    continue;
                }
                for cell in cells {
                    let mat = cell.mat2d();
                    let top_clips = local_clip.map(|clip| crate::scene_ir::ActiveClip::new(
                        clip.placed(|x, y| cell.mat4.apply_xy(x, y)), clip.inverted,
                    ));
                    collect_block_annotations(
                        doc,
                        &decode_ctx,
                        &ins.block_name,
                        &layer_states,
                        &text_styles,
                        &text_style_fonts,
                        &blk_bboxes,
                        &xclip_index,
                        &sort_index,
                        anno_active_scale_name.as_str(),
                        mat,
                        &ly,
                        (aci, rgb),
                        top_clips.as_slice(),
                        do_rot,
                        cos_a,
                        sin_a,
                        1,
                        &mut blk_stack,
                        None,
                        &mut referenced_styles,
                        &mut texts,
                        &mut dims,
                        &mut native_tables,
                        &mut Some(&mut geom_anchors),
                        &proxy_banners,
                        &mut proxy_banners_filtered,
                        &mut minsert_cells_truncated,
                        &mut table_non_finite_bbox_count,
                        &mut blk_visit_budget,
                    );
                }
            }
            EntityType::Viewport(_) => {}
            EntityType::RasterImage(img) => {
                *warning_counts.entry(dt.to_string()).or_insert(0) += 1;
                let samples = warning_samples.entry(dt.to_string()).or_default();
                if samples.len() < 5 {
                    let mut fname = img.file_path.trim().to_string();
                    if fname.is_empty() {
                        if let Some(dh) = img.definition_handle {
                            if let Some(ObjectType::ImageDefinition(def)) = doc.objects.get(&dh) {
                                fname = def.file_name.trim().to_string();
                            }
                        }
                    }
                    let label = if !fname.is_empty() {
                        format!("{} (layer={}, at=({:.1},{:.1}))", fname, ly, img.insertion_point.x, img.insertion_point.y)
                    } else {
                        format!("layer={}, at=({:.1},{:.1})", ly, img.insertion_point.x, img.insertion_point.y)
                    };
                    samples.push(label);
                }
            }
            EntityType::Ole2Frame(_) | EntityType::Underlay(_) | EntityType::Wipeout(_) => {
                *warning_counts.entry(dt.to_string()).or_insert(0) += 1;
                let samples = warning_samples.entry(dt.to_string()).or_default();
                if samples.len() < 5 {
                    if let Some(eb) = entity_bbox_rotated_indexed(doc, e, &blk_bboxes, Some(&xclip_index), cos_a, sin_a, do_rot) {
                        samples.push(format!("layer={}, at=({:.1},{:.1})", ly, 0.5 * (eb.0 + eb.2), 0.5 * (eb.1 + eb.3)));
                    } else {
                        samples.push(format!("layer={ly}"));
                    }
                }
            }
            EntityType::Solid3D(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::Region(_) => {
                *has_3d.entry(dt.to_string()).or_insert(0) += 1;
                if crate::rich_ir::explode_bridge::explode_acis_or_mline(e).is_empty() {
                    unexploded_acis_count += 1;
                }
            }
            EntityType::Face3D(_)
            | EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_) => {
                *has_3d.entry(dt.to_string()).or_insert(0) += 1;
            }
            EntityType::Unknown(_) | EntityType::Extended(_) => {
                let decoded_tarch = crate::protocol::decode_single_tarch_dxf_entity_scaled(e, doc.header.dim_scale);
                if let Some(dec) = decoded_tarch.as_ref() {
                    if matches!(dec.kind, crate::protocol::TarchEntityKind::Text) {
                        if let (Some(center), Some(txt), Some(height)) =
                            (dec.center, dec.label.as_ref(), dec.height)
                        {
                            let txt = txt.trim().to_string();
                            if !txt.is_empty() && height.is_finite() && height > 0.0 {
                                let (rx, ry) = if do_rot {
                                    rot_xy(center[0], center[1], cos_a, sin_a)
                                } else {
                                    (center[0], center[1])
                                };
                                let est_w =
                                    estimate_cad_text_width(&txt, height.abs().max(1e-3), 0.85);
                                texts.push(TextItem {
                                    x: rx,
                                    y: ry,
                                    cx: rx + 0.5 * est_w,
                                    cy: ry,
                                    text: txt,
                                    etype: dec.dxf_class.clone(),
                                    layer: ly.clone(),
                                    aci,
                                    rgb,
                                    height: norm_coord(height),
                                    handle: Some(h_hex_str.clone()),
                                    visual_bbox: None,
                                });
                            }
                        }
                    }
                }
                let is_tarch = decoded_tarch.is_some();
                if !is_tarch {
                    let is_opaque_proxy = match e {
                        EntityType::Unknown(_) => true,
                        EntityType::Extended(ext) => {
                            matches!(ext.data, acadrust::entities::ExtendedEntityData::Proxy(_))
                        }
                        _ => false,
                    };
                    if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &decode_ctx) {
                        if !pf.is_placeholder && (!pf.texts.is_empty() || !pf.polylines.is_empty()) {
                            if is_opaque_proxy {
                                proxy_fallback_extracted_count += 1;
                            }
                            let p_etype = proxy_text_etype(&pf.class_name);
                            for (tx, ty, th, raw_txt) in pf.texts {
                                let txt = decode_ctx.strip_mtext(&raw_txt, "");
                                if txt.is_empty() || !tx.is_finite() || !ty.is_finite() {
                                    continue;
                                }
                                if proxy_banners.is_proxy_banner(&txt, &pf.class_name) {
                                    proxy_banners_filtered += 1;
                                    continue;
                                }
                                let (rx, ry) = if do_rot {
                                    rot_xy(tx, ty, cos_a, sin_a)
                                } else {
                                    (tx, ty)
                                };
                                texts.push(TextItem {
                                    x: rx,
                                    y: ry,
                                    cx: rx,
                                    cy: ry,
                                    text: txt,
                                    etype: p_etype.to_string(),
                                    layer: ly.clone(),
                                    aci,
                                    rgb,
                                    height: norm_coord(th.abs()),
                                    handle: Some(h_hex_str.clone()),
                                    visual_bbox: None,
                                });
                            }
                        } else if is_opaque_proxy {
                            unextracted_proxy_count += 1;
                            let samples = warning_samples
                                .entry("ACAD_PROXY_UNEXTRACTED".to_string())
                                .or_default();
                            if samples.len() < 5 {
                                samples.push(format!("{} (layer={}, handle={})", pf.class_name, ly, h_hex_str));
                            }
                        }
                    } else if is_opaque_proxy {
                        unextracted_proxy_count += 1;
                        let samples = warning_samples
                            .entry("ACAD_PROXY_UNEXTRACTED".to_string())
                            .or_default();
                        if samples.len() < 5 {
                            samples.push(format!("layer={}, handle={}", ly, h_hex_str));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Single-source-of-truth WIPEOUT occlusion & XREF text projection shared with `NormalizedScene`
    // (`P1-7`, `BOMB-4`, `P1-D`, Cut 2): invokes scene build whenever the drawing has >= 1 `WIPEOUT`
    // OR external XREF so `inspect.texts` and `query --type ANY_TEXT` stay 100% consistent across
    // both WIPEOUT occlusion and external-reference (XREF) texts without duplicating XREF loading.
    crate::cache_version::check_cancelled()?;
    let mut occluded_entities_count = 0usize;
    // circular XREF chains are a nested-resolution failure invisible to the
    // top-level status scan; they surface through the same scene build inspect
    // already performs, at zero extra resolution cost
    let mut xref_cycle_cnt = 0usize;
    let xref_names_lower: HashSet<String> = doc
        .block_records
        .iter()
        .filter(|b| fidelity_ext::is_xref_block(b))
        .map(|b| b.name.to_ascii_lowercase())
        .collect();
    if scene_ir::doc_has_any_wipeout_or_xref(doc) {
        if let Ok(scene) = scene_ir::build_normalized_scene_tracked(
            doc,
            &host,
            &raw_layout,
            auto_rotate,
            &[],
            &policy,
            &mut deps,
        ) {
            occluded_entities_count = scene.occluded_entities_count;
            xref_cycle_cnt = scene
                .xref_issues
                .iter()
                .filter(|i| i.reason == "cycle")
                .map(|i| i.count)
                .sum();
            if !include_occluded && occluded_entities_count > 0 {
                let occ_ents: Vec<&scene_ir::SceneEntity> = scene
                    .entities
                    .iter()
                    .filter(|e| e.occluded_by_wipeout && e.text.is_some())
                    .collect();
                if !occ_ents.is_empty() {
                    texts.retain(|t| {
                        let is_occ = occ_ents.iter().any(|oe| {
                            let handle_match = match t.handle.as_deref() {
                                Some(h) => h.eq_ignore_ascii_case(&oe.handle_hex),
                                None => oe.text.as_deref() == Some(t.text.as_str()),
                            };
                            if !handle_match {
                                return false;
                            }
                            let oe_span = (oe.bbox[2] - oe.bbox[0])
                                .abs()
                                .max((oe.bbox[3] - oe.bbox[1]).abs());
                            let eps = oe_span.max(t.height.abs()).max(1e-9) * 0.05;
                            if let Some(vb) = t.visual_bbox {
                                vb[0] <= oe.bbox[2] + eps
                                    && vb[2] >= oe.bbox[0] - eps
                                    && vb[1] <= oe.bbox[3] + eps
                                    && vb[3] >= oe.bbox[1] - eps
                            } else {
                                let pad = oe_span.max(t.height.abs()).max(1e-9) * 0.25;
                                (t.cx >= oe.bbox[0] - pad
                                    && t.cx <= oe.bbox[2] + pad
                                    && t.cy >= oe.bbox[1] - pad
                                    && t.cy <= oe.bbox[3] + pad)
                                    || (t.x >= oe.bbox[0] - pad
                                        && t.x <= oe.bbox[2] + pad
                                        && t.y >= oe.bbox[1] - pad
                                        && t.y <= oe.bbox[3] + pad)
                            }
                        });
                        !is_occ
                    });
                }
            }
            if !xref_names_lower.is_empty() {
                let any_text_filter: HashSet<String> =
                    std::iter::once("any_text".to_string()).collect();
                for se in &scene.entities {
                    if !include_occluded && se.occluded_by_wipeout {
                        continue;
                    }
                    let from_xref = se
                        .block_path
                        .iter()
                        .any(|bn| xref_names_lower.contains(&bn.to_ascii_lowercase()));
                    if !from_xref {
                        continue;
                    }
                    let Some(ref raw_txt) = se.text else {
                        continue;
                    };
                    let txt = raw_txt.trim();
                    if txt.is_empty() {
                        continue;
                    }
                    if !crate::measure_search::entity_matches_type_filter_with_text(
                        &se.etype,
                        Some(txt),
                        &any_text_filter,
                    ) {
                        continue;
                    }
                    let (ax, ay) = se
                        .points
                        .first()
                        .map(|p| (p[0], p[1]))
                        .unwrap_or_else(|| {
                            (
                                0.5 * (se.bbox[0] + se.bbox[2]),
                                0.5 * (se.bbox[1] + se.bbox[3]),
                            )
                        });
                    let cx = 0.5 * (se.bbox[0] + se.bbox[2]);
                    let cy = 0.5 * (se.bbox[1] + se.bbox[3]);
                    let (rx, ry) = (ax, ay);
                    let h_upper = se.handle_hex.to_ascii_uppercase();
                    let visual_bbox = if is_finite_box((
                        se.bbox[0], se.bbox[1], se.bbox[2], se.bbox[3],
                    )) {
                        Some(se.bbox)
                    } else {
                        None
                    };
                    texts.push(TextItem {
                        x: rx,
                        y: ry,
                        cx,
                        cy,
                        text: txt.to_string(),
                        etype: se.etype.clone(),
                        layer: se.layer.clone(),
                        aci: if se.aci == 0 { 7 } else { se.aci },
                        rgb: se.rgb,
                        height: norm_coord(se.height),
                        handle: if h_upper.is_empty() {
                            None
                        } else {
                            Some(h_upper)
                        },
                        visual_bbox,
                    });
                }
            }
        }
    }

    // Deduplicate nearby identical texts & stitch single-char tokens ONLY for internal semantic
    // analyzers (title block, grid tables, design notes, callouts). Keep `inspect.texts` strictly
    // physical (excluding synthetic STITCHED_TOKEN and template ATTDEF) so `inspect.texts_total`
    // matches `query --type ANY_TEXT` losslessly while `stitched_tokens_total` is reported separately.
    let dedup_texts = dedup_and_stitch_texts_rs(texts.clone());
    let (lossless_texts, stitched_tokens_total) = prepare_lossless_texts_rs(texts);
    dims.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));

    let xrefs: Vec<String> = doc
        .block_records
        .iter()
        .filter(|b| fidelity_ext::is_xref_block(b))
        .map(|b| b.name.clone())
        .collect();

    // Canonical sheet bbox + full extents bbox reusing already-collected `boxes` (matches
    // PreparedLayout::prepare across inspect, render, pdf, tiles without duplicating SortOrderIndex).
    let bbox_details = rich_ir::normalize::compute_smart_bbox_details_for_inspect(
        doc,
        path,
        &raw_layout,
        &ents,
        &layer_states,
        &blk_bboxes,
        &xclip_index,
        cos_a,
        sin_a,
        do_rot,
        visible_entities,
        &mut boxes,
        &mut box_is_text,
    );
    let sheet_bbox = bbox_details
        .map(|r| BBoxDict::from_bounds(r.sheet.0, r.sheet.1, r.sheet.2, r.sheet.3));
    let extents_bbox = bbox_details
        .map(|r| BBoxDict::from_bounds(r.extents.0, r.extents.1, r.extents.2, r.extents.3));
    let bbox_outliers_excluded = bbox_details.map(|r| r.outliers_excluded).unwrap_or(0);
    let bbox = sheet_bbox.clone();
    drop(boxes);
    drop(box_is_text);
    bind_dim_targets_rs(&mut dims, &geom_anchors, &dedup_texts, bbox.as_ref());

    // 4.3 Rotation normalization: detect dominant sheet text orientation (char-weighted mode)
    // so rotated drawings (e.g. 30° / 90°) yield identical layout semantics even with `--no-rotate`,
    // while NEVER tilting an upright (`0°`) outer border or title block when only an oblique main
    // view (e.g. a 37° route alignment) accounts for >= 55% of sheet text characters.
    let layout_plot_info = crate::cad_protocol::extract_layout_plot_info(doc, &raw_layout);
    let (cand_rot_rad, angle_samples) =
        detect_dominant_text_angle_with_samples(doc, &ents, &layer_states, do_rot, ucs_deg);
    // Authoritative PaperSpace PlotSettings orientation: if the PaperSpace layout explicitly
    // specifies sheet dimensions and 0-deg plot rotation, inner oblique texts must not tilt the sheet.
    let mut layout_rot_rad = if !raw_layout.eq_ignore_ascii_case("Model")
        && layout_plot_info
            .as_ref()
            .is_some_and(|pi| pi.sheet_dimensions_in_paper_units().is_some() && pi.plot_rotation_deg.abs() < 1.0)
    {
        0.0
    } else {
        cand_rot_rad
    };
    let mut precomputed_zero_layout: Option<(
        Vec<GridTableItem>,
        usize,
        bool,
        Option<String>,
        Option<TitleBlockInfo>,
    )> = None;
    crate::cache_version::check_cancelled()?;
    let mut pslg_budget_capped = false;
    if layout_rot_rad.abs() > 2.0_f64.to_radians() {
        use std::f64::consts::{PI, TAU};
        let upright_tol = 3.0_f64.to_radians();
        let upright_w: usize = angle_samples
            .iter()
            .filter(|&&(_, _, ang, _)| {
                let mut d = (ang + PI).rem_euclid(TAU) - PI;
                if d < -PI {
                    d += TAU;
                }
                d.abs() <= upright_tol
            })
            .map(|&(_, _, _, w)| w)
            .sum();
        if upright_w >= 6 {
            let (z_gt, z_tot, z_trunc, z_skip) = extract_grid_tables_rs(
                doc,
                &ents,
                &layer_states,
                &dedup_texts,
                &native_tables,
                bbox.as_ref(),
                do_rot,
                cos_a,
                sin_a,
            );
            let z_tb = extract_title_block_layered_rs(
                doc,
                &decode_ctx,
                &ents,
                &layer_states,
                &text_style_fonts,
                &blk_bboxes,
                &dedup_texts,
                &z_gt,
                &native_tables,
                bbox.as_ref(),
                do_rot,
                cos_a,
                sin_a,
                &mut pslg_budget_capped,
            );
            let mut has_upright_tb = false;
            if let Some(ref tb) = z_tb {
                let text_bbox = tb.text_bbox();
                let pad = ((text_bbox[2] - text_bbox[0]).max(text_bbox[3] - text_bbox[1]) * 0.05).max(1e-4);
                let (mut tb_up, mut tb_tot) = (0usize, 0usize);
                for &(sx, sy, ang, w) in &angle_samples {
                    if sx >= text_bbox[0] - pad
                        && sx <= text_bbox[2] + pad
                        && sy >= text_bbox[1] - pad
                        && sy <= text_bbox[3] + pad
                    {
                        tb_tot += w;
                        let mut d = (ang + PI).rem_euclid(TAU) - PI;
                        if d < -PI {
                            d += TAU;
                        }
                        if d.abs() <= upright_tol {
                            tb_up += w;
                        }
                    }
                }
                if tb_tot > 0 && tb_up * 2 >= tb_tot {
                    has_upright_tb = true;
                }
            }
            let rot_deg_mod90 = layout_rot_rad.to_degrees().abs().rem_euclid(90.0);
            let is_oblique_angle = rot_deg_mod90 > 5.0 && rot_deg_mod90 < 85.0;
            let has_upright_border = !has_upright_tb
                && is_oblique_angle
                && upright_w >= 12
                && has_axis_aligned_outer_border(
                    doc,
                    &ents,
                    &layer_states,
                    do_rot,
                    cos_a,
                    sin_a,
                    bbox.as_ref(),
                );
            if has_upright_tb || has_upright_border {
                rule_telemetry::record_hit("layout.rotation_guarded_upright_frame");
                layout_rot_rad = 0.0;
                precomputed_zero_layout = Some((z_gt, z_tot, z_trunc, z_skip, z_tb));
            }
        }
    }
    let do_layout_rot = layout_rot_rad.abs() > 2.0_f64.to_radians();
    if do_layout_rot {
        rule_telemetry::record_hit("layout.rotation_normalized");
    }

    // Pure-Rust reading-order rows, vertical single-char CJK stitching & line-drawn grid tables.
    // When `do_layout_rot`, normalize working geometry/texts into the canonical horizontal frame
    // (`-layout_rot_rad`), run layout analyzers there, and transform output bboxes/points back.
    let ole_tables = advanced_tables::extract_ole_tables_for_layout_rs(doc, &raw_layout, &layer_states);
    let (
        text_rows,
        vertical_labels,
        mut grid_tables,
        mut grid_tables_total,
        mut grid_tables_truncated,
        grid_tables_skipped_reason,
        title_block,
        mut design_notes,
        callout_clusters,
        layout_canon_bbox,
        layout_canon_grid_bboxes,
        layout_canon_note_bboxes,
        layout_canon_tb_bbox,
    ) = if do_layout_rot {
        let lcos = (-layout_rot_rad).cos();
        let lsin = (-layout_rot_rad).sin();
        let icos = layout_rot_rad.cos();
        let isin = layout_rot_rad.sin();
        let total_rad = (if do_rot { -ucs_deg.to_radians() } else { 0.0 }) - layout_rot_rad;
        let (comb_cos, comb_sin) = (total_rad.cos(), total_rad.sin());

        let rot_raw_texts: Vec<TextItem> = lossless_texts
            .iter()
            .map(|t| rotate_text_item_copy(t, lcos, lsin))
            .collect();
        let canon_texts = dedup_and_stitch_texts_rs(rot_raw_texts);
        let canon_native_tables: Vec<NativeTableItem> = native_tables
            .iter()
            .map(|nt| {
                let mut c = nt.clone();
                c.bbox = rot_bbox_aabb(nt.bbox, lcos, lsin);
                c
            })
            .collect();
        let canon_ole_tables: Vec<advanced_tables::OleTableItem> = ole_tables
            .iter()
            .map(|ot| {
                let mut c = ot.clone();
                c.bbox = rot_bbox_aabb(ot.bbox, lcos, lsin);
                c
            })
            .collect();
        let mut canon_boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(visible_entities.min(65536));
        for &e in &ents {
            if !entity_is_visible(e, &layer_states) {
                continue;
            }
            if let Some(eb) = entity_bbox_rotated_indexed(
                doc,
                e,
                &blk_bboxes,
                Some(&xclip_index),
                comb_cos,
                comb_sin,
                true,
            ) {
                canon_boxes.push(eb);
            }
        }
        let canon_bbox = compute_smart_bbox_rs(&canon_boxes).or_else(|| bbox.clone());

        let mut tr = build_text_rows_rs(&canon_texts);
        let mut vl = extract_vertical_labels_rs(&canon_texts);
        let (mut gt, gt_tot, gt_trunc, gt_skip) = extract_grid_tables_rs(
            doc,
            &ents,
            &layer_states,
            &canon_texts,
            &canon_native_tables,
            canon_bbox.as_ref(),
            true,
            comb_cos,
            comb_sin,
        );
        let mut tb = extract_title_block_layered_rs(
            doc,
            &decode_ctx,
            &ents,
            &layer_states,
            &text_style_fonts,
            &blk_bboxes,
            &canon_texts,
            &gt,
            &canon_native_tables,
            canon_bbox.as_ref(),
            true,
            comb_cos,
            comb_sin,
            &mut pslg_budget_capped,
        );
        let mut dn = extract_design_notes_rs(
            &canon_texts,
            &gt,
            &canon_native_tables,
            &canon_ole_tables,
            tb.as_ref(),
        );
        let mut cc = extract_callout_clusters_rs(
            &ents,
            &layer_states,
            &canon_texts,
            &canon_native_tables,
            &gt,
            tb.as_ref(),
            &dn,
            true,
            comb_cos,
            comb_sin,
        );

        let canon_gt_bbs: Vec<[f64; 4]> = gt.iter().map(|g| g.bbox).collect();
        let canon_dn_bbs: Vec<[f64; 4]> = dn.iter().map(|n| n.bbox).collect();
        let canon_tb_bb = tb.as_ref().map(|t| t.bbox);

        for row in &mut tr {
            let (wx, wy) = rot_xy(row.x_min, row.y, icos, isin);
            let (wx2, _) = rot_xy(row.x_max, row.y, icos, isin);
            row.y = norm_coord(wy);
            row.x_min = norm_coord(wx.min(wx2));
            row.x_max = norm_coord(wx.max(wx2));
        }
        for v in &mut vl {
            let (wx, wy) = rot_xy(v.x, v.y, icos, isin);
            v.x = norm_coord(wx);
            v.y = norm_coord(wy);
            v.bbox = rot_bbox_aabb(v.bbox, icos, isin);
        }
        for g in &mut gt {
            g.bbox = rot_bbox_aabb(g.bbox, icos, isin);
        }
        if let Some(ref mut t) = tb {
            t.bbox = rot_bbox_aabb(t.bbox, icos, isin);
        }
        for n in &mut dn {
            n.bbox = rot_bbox_aabb(n.bbox, icos, isin);
        }
        for c in &mut cc {
            let (wx, wy) = rot_xy(c.x, c.y, icos, isin);
            c.x = norm_coord(wx);
            c.y = norm_coord(wy);
            c.bbox = rot_bbox_aabb(c.bbox, icos, isin);
        }
        (
            tr,
            vl,
            gt,
            gt_tot,
            gt_trunc,
            gt_skip,
            tb,
            dn,
            cc,
            canon_bbox,
            canon_gt_bbs,
            canon_dn_bbs,
            canon_tb_bb,
        )
    } else {
        let tr = build_text_rows_rs(&dedup_texts);
        let vl = extract_vertical_labels_rs(&dedup_texts);
        let (gt, gt_tot, gt_trunc, gt_skip, tb) =
            if let Some((z_gt, z_tot, z_trunc, z_skip, z_tb)) = precomputed_zero_layout {
                (z_gt, z_tot, z_trunc, z_skip, z_tb)
            } else {
                let (gt, gt_tot, gt_trunc, gt_skip) = extract_grid_tables_rs(
                    doc,
                    &ents,
                    &layer_states,
                    &dedup_texts,
                    &native_tables,
                    bbox.as_ref(),
                    do_rot,
                    cos_a,
                    sin_a,
                );
                let tb = extract_title_block_layered_rs(
                    doc,
                    &decode_ctx,
                    &ents,
                    &layer_states,
                    &text_style_fonts,
                    &blk_bboxes,
                    &dedup_texts,
                    &gt,
                    &native_tables,
                    bbox.as_ref(),
                    do_rot,
                    cos_a,
                    sin_a,
                    &mut pslg_budget_capped,
                );
                (gt, gt_tot, gt_trunc, gt_skip, tb)
            };
        let dn = extract_design_notes_rs(
            &dedup_texts,
            &gt,
            &native_tables,
            &ole_tables,
            tb.as_ref(),
        );
        let cc = extract_callout_clusters_rs(
            &ents,
            &layer_states,
            &dedup_texts,
            &native_tables,
            &gt,
            tb.as_ref(),
            &dn,
            do_rot,
            cos_a,
            sin_a,
        );
        (
            tr,
            vl,
            gt,
            gt_tot,
            gt_trunc,
            gt_skip,
            tb,
            dn,
            cc,
            None,
            Vec::new(),
            Vec::new(),
            None,
        )
    };

    // Auto Model retains its historical hybrid output. Explicit Model only advertises
    // paper content in summaries. The "all" caller already inspects each layout.
    let mut paper_layouts_summary: Vec<PaperLayoutSummary> = Vec::new();
    let hybrid = layout_arg.is_empty() || layout_arg.eq_ignore_ascii_case("auto");
    if (hybrid || discover_paper) && raw_layout.eq_ignore_ascii_case("Model") {
        for ls_sum in &layouts {
            crate::cache_version::check_cancelled()?;
            if ls_sum.raw_name.eq_ignore_ascii_case("Model") || ls_sum.entities == 0 {
                continue;
            }
            let ps_ents = layout_entities(doc, ls_sum.block_handle);
            let mut ps_styles = HashSet::new();
            let mut ps_banners_filtered = 0;
            let mut ps_texts: Vec<TextItem> = Vec::new();
            let mut ps_dims: Vec<DimItem> = Vec::new();
            let mut ps_native_tables: Vec<NativeTableItem> = Vec::new();
            let mut ps_boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
            let mut ps_stack: Vec<String> = Vec::new();
            for &pe in &ps_ents {
                crate::cache_version::check_cancelled()?;
                if !entity_is_visible(pe, &layer_states) {
                    continue;
                }
                if let Some(eb) =
                    entity_bbox_rotated_indexed(doc, pe, &blk_bboxes, Some(&xclip_index), 1.0, 0.0, false)
                {
                    ps_boxes.push(eb);
                }
                let ply = pe.common().layer.clone();
                let (paci, prgb) = resolve_effective_entity_color(
                    pe.common().color,
                    &ply,
                    &layer_states,
                    (7, None),
                );
                let ph_hex = format!("{:X}", pe.common().handle.value());
                match pe {
                    EntityType::Text(t) => {
                        ps_styles.insert(t.style.to_ascii_lowercase());
                        let sfont = style_font_name(&text_style_fonts, &t.style);
                        let txt = decode_ctx
                            .resolve_entity_field_text(doc, t.common.xdictionary_handle, sfont)
                            .unwrap_or_else(|| decode_ctx.decode_text(&t.value, sfont))
                            .trim()
                            .to_string();
                        if !txt.is_empty() {
                            let (ox, oy) = text_anchor_ocs(t);
                            let (cox, coy) = text_entity_visual_center_ocs(t, &txt, &text_styles);
                            let vb = visual_corners_aabb_xf(
                                text_visual_corners_2d(t, &decode_ctx),
                                None,
                                false,
                                1.0,
                                0.0,
                            );
                            ps_texts.push(TextItem {
                                x: norm_coord(ox),
                                y: norm_coord(oy),
                                cx: cox,
                                cy: coy,
                                text: txt,
                                etype: "TEXT".to_string(),
                                layer: ply,
                                aci: paci,
                                rgb: prgb,
                                height: norm_coord(t.height),
                                handle: Some(ph_hex),
                                visual_bbox: vb,
                            });
                        }
                    }
                    EntityType::MText(m) => {
                        ps_styles.insert(m.style.to_ascii_lowercase());
                        let sfont = style_font_name(&text_style_fonts, &m.style);
                        let txt = decode_ctx
                            .resolve_entity_field_text(doc, m.common.xdictionary_handle, sfont)
                            .unwrap_or_else(|| decode_ctx.strip_mtext(&m.value, sfont));
                        if !txt.is_empty() {
                            let (cox, coy) = mtext_entity_visual_center_wcs(m, &txt, &text_styles);
                            let vb = visual_corners_aabb_xf(
                                mtext_visual_corners_2d(m, &decode_ctx),
                                None,
                                false,
                                1.0,
                                0.0,
                            );
                            ps_texts.push(TextItem {
                                x: norm_coord(m.insertion_point.x),
                                y: norm_coord(m.insertion_point.y),
                                cx: cox,
                                cy: coy,
                                text: txt,
                                etype: "MTEXT".to_string(),
                                layer: ply,
                                aci: paci,
                                rgb: prgb,
                                height: norm_coord(m.height),
                                handle: Some(ph_hex),
                                visual_bbox: vb,
                            });
                        }
                    }
                    EntityType::Table(tb) => {
                        extract_table_entity(
                            doc,
                            &decode_ctx,
                            pe,
                            tb,
                            &ply,
                            paci,
                            prgb,
                            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                            &blk_bboxes,
                            &xclip_index,
                            false,
                            1.0,
                            0.0,
                            Some(&ls_sum.name),
                            &mut ps_texts,
                            &mut ps_native_tables,
                            &mut table_non_finite_bbox_count,
                        );
                    }
                    other if cad_kernel::is_insert(other) => {
                        let ins = cad_kernel::as_insert(other).unwrap();
                        for att in &ins.attributes {
                            let att_ly = eff_entity_layer(&att.common.layer, &ins.common.layer, 1);
                            if att.flags.invisible || att.common.invisible || !eff_entity_visible(other, att_ly, &layer_states) {
                                continue;
                            }
                            ps_styles.insert(att.text_style.to_ascii_lowercase());
                            let txt = decode_ctx.extract_attrib_text(
                                doc,
                                att,
                                style_font_name(&text_style_fonts, &att.text_style),
                            );
                            if !txt.is_empty() {
                                let (ox, oy) = attrib_anchor_xy(att);
                                let vb = visual_corners_aabb_xf(
                                    attrib_visual_corners_2d(att, &decode_ctx),
                                    None,
                                    false,
                                    1.0,
                                    0.0,
                                );
                                let (att_aci, att_rgb) = resolve_effective_entity_color(
                                    att.common.color,
                                    att_ly,
                                    &layer_states,
                                    (paci, prgb),
                                );
                                ps_texts.push(TextItem {
                                    x: norm_coord(ox),
                                    y: norm_coord(oy),
                                    cx: ox,
                                    cy: oy,
                                    text: txt,
                                    etype: "ATTRIB".to_string(),
                                    layer: att_ly.to_owned(),
                                    aci: att_aci,
                                    rgb: att_rgb,
                                    height: norm_coord(att.height),
                                    handle: Some(ph_hex.clone()),
                                    visual_bbox: vb,
                                });
                            }
                        }
                        let bp = cad_kernel::block_base_point(doc, &ins.block_name);
                        let local_clip = xclip_index.get(ins);
                        let max_cells = (cad_kernel::MAX_MINSERT_DIM as usize)
                            * (cad_kernel::MAX_MINSERT_DIM as usize);
                        let (cells, truncated) = cad_kernel::expand_insert_cells_se3_capped(
                            ins,
                            bp,
                            None,
                            cad_kernel::MAX_MINSERT_DIM,
                            max_cells,
                        );
                        if truncated {
                            minsert_cells_truncated += 1;
                        }
                        if cad_kernel::check_block_expand(0, &ins.block_name, &ps_stack)
                            != cad_kernel::BlockExpandGuard::Allow
                        {
                            continue;
                        }
                        for cell in cells {
                            let mat = cell.mat2d();
                            let ps_clips = local_clip.map(|clip| crate::scene_ir::ActiveClip::new(
                                clip.placed(|x, y| cell.mat4.apply_xy(x, y)), clip.inverted,
                            ));
                            collect_block_annotations(
                                doc,
                                &decode_ctx,
                                &ins.block_name,
                                &layer_states,
                                &text_styles,
                                &text_style_fonts,
                                &blk_bboxes,
                                &xclip_index,
                                &sort_index,
                                anno_active_scale_name.as_str(),
                                mat,
                                &ply,
                                (paci, prgb),
                                ps_clips.as_slice(),
                                false,
                                1.0,
                                0.0,
                                1,
                                &mut ps_stack,
                                Some(ls_sum.name.as_str()),
                                &mut ps_styles,
                                &mut ps_texts,
                                &mut ps_dims,
                                &mut ps_native_tables,
                                &mut None,
                                &proxy_banners,
                                &mut ps_banners_filtered,
                                &mut minsert_cells_truncated,
                                &mut table_non_finite_bbox_count,
                                &mut blk_visit_budget,
                            );
                        }
                    }
                    _ => {}
                }
            }
            if hybrid {
                referenced_styles.extend(ps_styles);
                proxy_banners_filtered += ps_banners_filtered;
            }
            if ps_texts.is_empty() && ps_native_tables.is_empty() {
                continue;
            }
            let ps_texts = dedup_and_stitch_texts_rs(ps_texts);
            let ps_bbox = compute_smart_bbox_rs(&ps_boxes);
            let (mut ps_grid_tables, ps_gt_tot, ps_gt_trunc, _) = extract_grid_tables_rs(
                doc,
                &ps_ents,
                &layer_states,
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
            let ps_tb = extract_title_block_layered_rs(
                doc,
                &decode_ctx,
                &ps_ents,
                &layer_states,
                &text_style_fonts,
                &blk_bboxes,
                &ps_texts,
                &ps_grid_tables,
                &ps_native_tables,
                ps_bbox.as_ref(),
                false,
                1.0,
                0.0,
                &mut ps_pslg_capped,
            );
            if hybrid && ps_pslg_capped {
                pslg_budget_capped = true;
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
                native_table_titles: ps_native_tables.iter().filter_map(|t| t.table_title.clone()).collect(),
                title_block_budget_capped: ps_pslg_capped,
            });
            if !hybrid {
                continue;
            }
            native_tables.extend(ps_native_tables);
            grid_tables_total += ps_gt_tot;
            if ps_gt_trunc || grid_tables.len() + ps_grid_tables.len() > 64 {
                grid_tables_truncated = true;
            }
            for gt in ps_grid_tables {
                if grid_tables.len() >= 64 {
                    grid_tables_truncated = true;
                    break;
                }
                grid_tables.push(gt);
            }
            design_notes.extend(ps_notes);
        }
    }

    let mut solid_3d_count: usize = *has_3d.get("3DSOLID").unwrap_or(&0)
        + *has_3d.get("SURFACE").unwrap_or(&0)
        + *has_3d.get("MESH").unwrap_or(&0)
        + *has_3d.get("POLYFACE").unwrap_or(&0)
        + *has_3d.get("POLYFACE_MESH").unwrap_or(&0)
        + *has_3d.get("POLYGONMESH").unwrap_or(&0);
    let mut denom_3d = visible_entities.max(1);
    // If active layout is PaperSpace with VIEWPORT(s), also inspect *Model_Space for 3D solids
    if !raw_layout.eq_ignore_ascii_case("Model")
        && entity_types.get("VIEWPORT").copied().unwrap_or(0) > 0
    {
        if let Some(mbr) = doc.block_records.get("*Model_Space") {
            let mut m_vis = 0usize;
            let mut m_3d = 0usize;
            for &mh in &mbr.entity_handles {
                if let Some(me) = doc.get_entity(mh) {
                    if !entity_is_visible(me, &layer_states) {
                        continue;
                    }
                    m_vis += 1;
                    let k3d = match me {
                        EntityType::Solid3D(_) => Some("3DSOLID"),
                        EntityType::Surface(_) => Some("SURFACE"),
                        EntityType::Mesh(_) => Some("MESH"),
                        EntityType::PolyfaceMesh(_) => Some("POLYFACE"),
                        EntityType::PolygonMesh(_) => Some("POLYGONMESH"),
                        _ => None,
                    };
                    if let Some(k) = k3d {
                        m_3d += 1;
                        *has_3d.entry(k.to_string()).or_insert(0) += 1;
                    }
                }
            }
            if m_3d > solid_3d_count {
                solid_3d_count = m_3d;
                denom_3d = m_vis.max(1);
            }
        }
    }
    let (needs_oda_fallback, oda_fallback_reason) = if solid_3d_count >= 5
        && (solid_3d_count * 2 >= denom_3d
            || (solid_3d_count >= 20 && dedup_texts.len() < 15))
    {
        (
            true,
            Some(format!("3d_solid_dominant({solid_3d_count}/{denom_3d})")),
        )
    } else {
        (false, None)
    };

    let rich_other_layouts: Vec<LayoutSummary> = layouts
        .iter()
        .filter(|l| l.raw_name != raw_layout && (l.entities >= 20 || l.annotations >= 5 || l.direct_native_tables > 0))
        .cloned()
        .collect();
    let paper_titles: HashMap<_, _> = paper_layouts_summary.iter()
        .filter_map(|p| Some((p.name.as_str(), p.title_block.as_ref()?.drawing_title.as_ref()?)))
        .collect();
    let other_layouts: Vec<OtherLayoutHint> = layouts
        .iter()
        .filter(|l| l.raw_name != raw_layout && l.entities > 0)
        .map(|l| OtherLayoutHint {
            name: l.name.clone(),
            entities: l.entities,
            texts: l.annotations,
            direct_native_tables: l.direct_native_tables,
            drawing_title: paper_titles.get(l.name.as_str()).copied().cloned(),
            hint: format!("Re-run with --layout \"{}\"", l.name),
        })
        .collect();

    let geodata = tiles::extract_geodata_rs(doc, probe.dxf_has_geodata_marker.then_some(path));
    let diagonal_headers: Vec<advanced_tables::DiagonalHeaderInfo> =
        advanced_tables::detect_all_diagonal_headers_rs(
            doc,
            &ents,
            &grid_tables,
            &dedup_texts,
            do_rot,
            cos_a,
            sin_a,
        )
        .into_iter()
        .map(|(_, info)| info)
        .collect();
    let stitched_tables = advanced_tables::stitch_split_tables_rs(&grid_tables, &native_tables);
    if proxy_fallback_extracted_count > 0 {
        warning_counts.insert(
            "ACAD_PROXY_FALLBACK".to_string(),
            proxy_fallback_extracted_count,
        );
    }
    if unextracted_proxy_count > 0 {
        warning_counts.insert(
            "ACAD_PROXY_UNEXTRACTED".to_string(),
            unextracted_proxy_count,
        );
    }
    let unrendered_ole = ole_tables.iter().filter(|o| !o.extracted).count();
    let (needs_oda_fallback, oda_fallback_reason) = if needs_oda_fallback {
        (needs_oda_fallback, oda_fallback_reason)
    } else if unrendered_ole > 0 {
        (true, Some(format!("ole2frame_unrendered({unrendered_ole})")))
    } else if probe.tianzheng_suspected {
        (true, Some("tianzheng_suspected".to_string()))
    } else if probe.unknown_entities > 0 {
        (
            true,
            Some(format!("unknown_entities({})", probe.unknown_entities)),
        )
    } else if unextracted_proxy_count > 0 {
        (
            true,
            Some(format!(
                "unextracted_proxy_entities({unextracted_proxy_count})"
            )),
        )
    } else {
        (false, None)
    };
    let xref_status = fidelity_ext::collect_xref_status_rs(doc, path);

    // Missing SHX font telemetry (check referenced TextStyle .shx names against doc_dir + CADPEEK_SHX_DIR / standard dirs)
    let shx_reg = &decode_ctx.shx_registry;
    let mut missing_shx_seen: HashSet<String> = HashSet::new();
    let mut missing_shx_fonts: Vec<String> = Vec::new();
    // With no direct text, dimensions, inserts and viewports can still reference styles.
    let check_all_styles = referenced_styles.is_empty() && entity_types.keys().any(|kind| {
        !matches!(kind.as_str(), "LINE" | "ARC" | "CIRCLE" | "ELLIPSE" | "SPLINE"
            | "POINT" | "LWPOLYLINE" | "POLYLINE" | "SOLID" | "3DFACE")
    });
    for ts in doc.text_styles.iter().filter(|ts| {
        check_all_styles || referenced_styles.contains(&ts.name.to_ascii_lowercase())
    }) {
        for (fname, is_big) in [(&ts.font_file, false), (&ts.big_font_file, true)] {
            let trimmed = fname.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            let is_ttf = lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf");
            if is_ttf {
                continue;
            }
            if lower.ends_with(".shx") || is_big || !lower.contains('.') {
                if shx_reg.get(trimmed).is_none() && missing_shx_seen.insert(lower) {
                    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).to_string();
                    missing_shx_fonts.push(base);
                }
            }
        }
    }
    missing_shx_fonts.sort();
    let calibrated_scale = compute_calibrated_scale_from_dims(&dims);
    let raw_unit_mismatch = detect_unit_mismatch_from_texts(
        doc.header.insertion_units,
        design_notes
            .iter()
            .map(|n| n.text.as_str())
            .chain(dedup_texts.iter().map(|t| t.text.as_str())),
    );
    let (_, _, _, emit_unit_warn) = resolve_area_m2_calibration(
        None,
        None,
        doc.header.insertion_units,
        None,
        raw_unit_mismatch.as_ref(),
        calibrated_scale.as_ref(),
    );
    let unit_mismatch_warning = if emit_unit_warn {
        raw_unit_mismatch
    } else {
        None
    };

    let (depth_truncated_count, cycle_refs_count) = count_block_limits(doc, &ents, &layer_states);
    if depth_truncated_count > 0 {
        warning_counts.insert("block_depth_truncated".to_string(), depth_truncated_count);
    }
    if cycle_refs_count > 0 {
        warning_counts.insert("block_cycle_refs".to_string(), cycle_refs_count);
    }
    if probe.invalid_entities > 0 {
        warning_counts.insert("invalid_coordinates".to_string(), probe.invalid_entities);
        let invalid_samples = probe.clean_invalid_entity_samples();
        if !invalid_samples.is_empty() {
            warning_samples.insert("invalid_coordinates".to_string(), invalid_samples);
        }
    }
    let unresolved_br = probe.unresolved_block_records();
    if unresolved_br > 0 {
        warning_counts.insert("unresolved_block_records".to_string(), unresolved_br);
    }
    let degen_dropped = probe.degenerate_entities_dropped();
    if degen_dropped > 0 {
        warning_counts.insert("degenerate_entities_dropped".to_string(), degen_dropped);
        let degen_samples = probe.degenerate_entity_samples();
        if !degen_samples.is_empty() {
            warning_samples.insert("degenerate_entities_dropped".to_string(), degen_samples);
        }
    }
    let missing_xrefs_cnt = xref_status
        .iter()
        .filter(|x| !x.found && !x.blocked_by_sandbox)
        .count();
    if missing_xrefs_cnt > 0 {
        warning_counts.insert("missing_xrefs".to_string(), missing_xrefs_cnt);
    }
    if xref_cycle_cnt > 0 {
        warning_counts.insert("xref_cycle_truncated".to_string(), xref_cycle_cnt);
    }
    if probe.minsert_clamped_count > 0 {
        warning_counts.insert("minsert_grid_clamped".to_string(), probe.minsert_clamped_count);
    }
    if minsert_cells_truncated > 0 {
        warning_counts.insert("minsert_cells_truncated".to_string(), minsert_cells_truncated);
    }
    if table_non_finite_bbox_count > 0 {
        warning_counts.insert(
            "table_non_finite_bbox".to_string(),
            table_non_finite_bbox_count,
        );
    }
    for (&err_code, &cnt) in &spline_error_counts {
        *warning_counts.entry(err_code.to_string()).or_insert(0) += cnt;
    }

    let mut degraded_reasons: Vec<String> = Vec::new();
    for (&err_code, &cnt) in &spline_error_counts {
        let tag = if cnt > 1 {
            format!("{err_code}({cnt})")
        } else {
            err_code.to_string()
        };
        if !degraded_reasons.iter().any(|r| r == &tag) {
            degraded_reasons.push(tag);
        }
    }
    if grid_tables_skipped_reason.as_deref() == Some("segment_budget_exhausted") {
        degraded_reasons.push("grid_tables_segment_budget_exhausted".into());
    }
    if solid_3d_count >= 5
        && (solid_3d_count * 2 >= denom_3d || (solid_3d_count >= 20 && dedup_texts.len() < 15))
    {
        degraded_reasons.push(format!("3d_solid_dominant({solid_3d_count}/{denom_3d})"));
    }
    if unrendered_ole > 0 {
        degraded_reasons.push(format!("ole2frame_unrendered({unrendered_ole})"));
    }
    if probe.tianzheng_suspected {
        degraded_reasons.push("tianzheng_suspected".to_string());
    }
    if probe.unknown_entities > 0 {
        degraded_reasons.push(format!("unknown_entities({})", probe.unknown_entities));
    }
    if unextracted_proxy_count > 0 {
        degraded_reasons.push(format!("unextracted_proxy_entities({unextracted_proxy_count})"));
    }
    if proxy_banners_filtered > 0 {
        warning_counts.insert("proxy_class_banners_filtered".to_string(), proxy_banners_filtered);
        degraded_reasons.push(format!("proxy_class_banners_filtered({proxy_banners_filtered})"));
    }
    if unexploded_acis_count > 0 {
        warning_counts.insert("acis_sab_3dsolid_unexploded".to_string(), unexploded_acis_count);
        degraded_reasons.push(format!("acis_sab_3dsolid_unexploded({unexploded_acis_count})"));
    }
    if probe.invalid_entities > 0 {
        degraded_reasons.push(format!("invalid_coordinates({})", probe.invalid_entities));
    }
    if degen_dropped > 0 {
        degraded_reasons.push(format!("degenerate_entities_dropped({degen_dropped})"));
    }
    if missing_xrefs_cnt > 0 {
        degraded_reasons.push(DegradedReasonKind::MissingXrefs.format_with_count(missing_xrefs_cnt));
    }
    if xref_cycle_cnt > 0 {
        degraded_reasons.push(DegradedReasonKind::XrefCycleTruncated.format_with_count(xref_cycle_cnt));
    }
    if depth_truncated_count > 0 {
        degraded_reasons.push(format!("block_depth_truncated({depth_truncated_count})"));
    }
    if minsert_cells_truncated > 0 {
        degraded_reasons.push(format!("minsert_cells_truncated({minsert_cells_truncated})"));
    }
    if table_non_finite_bbox_count > 0 {
        degraded_reasons.push(format!("table_non_finite_bbox({table_non_finite_bbox_count})"));
    }
    if cycle_refs_count > 0 {
        degraded_reasons.push(format!("block_cycle_refs({cycle_refs_count})"));
    }
    if !missing_shx_fonts.is_empty() {
        degraded_reasons.push(format!("missing_shx_fonts({})", missing_shx_fonts.len()));
    }
    if pslg_budget_capped {
        degraded_reasons.push("titleblock_pslg_budget_capped".to_string());
    }
    append_doc_degraded_reasons(&mut degraded_reasons, &probe, &xref_status);
    let degraded = !degraded_reasons.is_empty();
    let dynamic_fields = collect_dynamic_fields_rs(doc);
    let (undecodable_percent_codes, rebar_font_inferred_by_name) = decode_ctx.snapshot_telemetry();
    if undecodable_percent_codes > 0 {
        *warning_counts
            .entry("undecodable_percent_code".to_string())
            .or_insert(0) += undecodable_percent_codes;
    }

    // Inside a request for this path string: the version the request loaded (or parsed) the
    // host at, plus the dependencies tracked above. An identity already recorded wins.
    let doc_id = match crate::doc_loader::request_host_version(path_str) {
        Some(version) => Some(
            crate::doc_loader::derive_request_identity(path_str, version, &deps, &policy, &host)?.0,
        ),
        None => None,
    };

    crate::cache_version::check_cancelled()?;
    Ok(InspectOutput {
        ok: true,
        doc_id,
        probe,
        active_layout: decode_ctx.decode_text(&raw_layout, ""),
        raw_layout,
        layout_selection_reason,
        ucs_deg,
        visible_entities,
        entity_count_basis: "raw_active_layout_unexpanded".to_string(),
        bbox,
        sheet_bbox,
        extents_bbox,
        bbox_outliers_excluded,
        layouts,
        rich_other_layouts,
        other_layouts,
        entity_types,
        layers_counts,
        aci_counts,
        texts: lossless_texts,
        text_rows,
        vertical_labels,
        callout_clusters,
        dims,
        native_tables,
        grid_tables,
        grid_tables_total,
        grid_tables_truncated,
        grid_tables_skipped_reason,
        design_notes,
        title_block,
        xrefs,
        has_3d,
        needs_oda_fallback,
        oda_fallback_reason,
        degraded,
        degraded_reasons,
        degraded_hints: Vec::new(),
        calibrated_scale,
        warning_counts,
        warning_samples,
        entity_rows,
        entity_rows_total,
        geodata,
        diagonal_headers,
        stitched_tables,
        ole_tables,
        xref_status,
        missing_shx_fonts,
        rebar_font_inferred_by_name,
        undecodable_percent_codes,
        unit_mismatch_warning,
        depth_truncated_count,
        cycle_refs_count,
        stitched_tokens_total,
        occluded_entities_count,
        paper_layouts_summary,
        dynamic_fields,
        layout_rot_rad: if do_layout_rot { layout_rot_rad } else { 0.0 },
        layout_canon_bbox,
        layout_canon_grid_bboxes,
        layout_canon_note_bboxes,
        layout_canon_tb_bbox,
    })
}

pub fn truncate_json_array(val: Option<&mut serde_json::Value>, cap: usize) -> (usize, bool) {
    let Some(serde_json::Value::Array(arr)) = val else {
        return (0, false);
    };
    let total = arr.len();
    if total > cap {
        arr.truncate(cap);
        (total, true)
    } else {
        (total, false)
    }
}

struct CountingWriter(usize);

impl std::io::Write for CountingWriter {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Zero-allocation serialized JSON byte length measurement (replaces `serde_json::to_string(v).len()`).
#[inline]
fn json_byte_len<T: serde::Serialize + ?Sized>(val: &T) -> usize {
    let mut cw = CountingWriter(0);
    if serde_json::to_writer(&mut cw, val).is_ok() {
        cw.0
    } else {
        0
    }
}

pub fn format_inspect_obj_value(
    res: &InspectOutput,
    fields: Option<&str>,
    full: bool,
    max_texts: usize,
    include_entities: bool,
) -> serde_json::Value {
    // Build common small projections directly, preserving mandatory counts and truncation flags.
    // Unknown or richer fields use the normal serializer to retain the exact public schema.
    if let Some(wanted) = v7_bridge::parse_fields_set(fields) {
        if wanted.iter().all(|key| matches!(key.as_str(),
            "bbox" | "sheet_bbox" | "extents_bbox" | "active_layout" | "visible_entities"
            | "texts" | "dims" | "frames" | "entity_rows" | "title_block" | "grid_tables"
            | "design_notes" | "native_tables" | "callout_clusters"))
        {
            let cap = if full { usize::MAX } else { max_texts };
            let mut value = serde_json::json!({
                "ok": true,
                "entity_count_basis": res.entity_count_basis,
                "texts_total": res.texts.len(), "texts_truncated": res.texts.len() > cap,
                "dims_total": res.dims.len(), "dims_truncated": res.dims.len() > cap,
                "callout_clusters_total": res.callout_clusters.len(),
                "callout_clusters_truncated": res.callout_clusters.len() > cap,
                "entity_rows_total": res.entity_rows_total, "grid_tables_total": res.grid_tables_total,
                "grid_tables_truncated": res.grid_tables_truncated, "stitched_tokens_total": res.stitched_tokens_total,
            });
            macro_rules! project {
                ($key:ident, $expr:expr) => {
                    if wanted.contains(stringify!($key)) {
                        value[stringify!($key)] = serde_json::json!($expr);
                    }
                };
            }
            project!(bbox, res.bbox);
            if res.sheet_bbox.is_some() { project!(sheet_bbox, res.sheet_bbox); }
            if res.extents_bbox.is_some() { project!(extents_bbox, res.extents_bbox); }
            project!(active_layout, res.active_layout);
            project!(visible_entities, res.visible_entities);
            project!(texts, &res.texts[..res.texts.len().min(cap)]);
            project!(dims, &res.dims[..res.dims.len().min(cap)]);
            project!(callout_clusters, &res.callout_clusters[..res.callout_clusters.len().min(cap)]);
            project!(title_block, res.title_block);
            project!(grid_tables, res.grid_tables);
            project!(native_tables, res.native_tables);
            project!(design_notes, res.design_notes);
            if include_entities { project!(entity_rows, res.entity_rows); }
            return value;
        }
    }
    let mut val = serde_json::to_value(res).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), serde_json::Value::Bool(true));
        let entity_rows_total = res.entity_rows_total;
        let entity_rows_omitted = !include_entities;
        if include_entities {
            obj.insert("entity_rows".into(), serde_json::json!(res.entity_rows));
        }
        if full {
            obj.insert("summary_mode".into(), serde_json::Value::Bool(false));
            obj.insert("texts_total".into(), serde_json::json!(res.texts.len()));
            obj.insert("texts_truncated".into(), serde_json::Value::Bool(false));
            obj.insert("dims_total".into(), serde_json::json!(res.dims.len()));
            obj.insert("dims_truncated".into(), serde_json::Value::Bool(false));
            obj.insert(
                "callout_clusters_total".into(),
                serde_json::json!(res.callout_clusters.len()),
            );
            obj.insert(
                "callout_clusters_truncated".into(),
                serde_json::Value::Bool(false),
            );
            obj.insert(
                "entity_rows_total".into(),
                serde_json::json!(entity_rows_total),
            );
            obj.insert(
                "entity_rows_omitted".into(),
                serde_json::Value::Bool(entity_rows_omitted),
            );
        } else {
            let (texts_total, texts_truncated) =
                truncate_json_array(obj.get_mut("texts"), max_texts);
            let (dims_total, dims_truncated) =
                truncate_json_array(obj.get_mut("dims"), max_texts);
            let (callout_clusters_total, callout_clusters_truncated) =
                truncate_json_array(obj.get_mut("callout_clusters"), max_texts);

            obj.insert("summary_mode".into(), serde_json::Value::Bool(true));
            obj.insert("texts_total".into(), serde_json::json!(texts_total));
            obj.insert("texts_truncated".into(), serde_json::Value::Bool(texts_truncated));
            obj.insert("dims_total".into(), serde_json::json!(dims_total));
            obj.insert("dims_truncated".into(), serde_json::Value::Bool(dims_truncated));
            obj.insert(
                "callout_clusters_total".into(),
                serde_json::json!(callout_clusters_total),
            );
            obj.insert(
                "callout_clusters_truncated".into(),
                serde_json::Value::Bool(callout_clusters_truncated),
            );
            obj.insert(
                "entity_rows_total".into(),
                serde_json::json!(entity_rows_total),
            );
            obj.insert(
                "entity_rows_omitted".into(),
                serde_json::Value::Bool(entity_rows_omitted),
            );
            let query_hint = "Use cad_query(file, bbox=frame_or_subview_bbox, types=['DIMENSION'|'ANY_TEXT'], offset=0, limit=200) or cad_query(file, text='keyword', bbox=...) from offset=0 for lossless retrieval.";
            if texts_truncated {
                let hint = format!(
                    "Text summary capped at {max_texts} of {texts_total} texts. \
                     Use --max-texts / max_texts or --full / full to lift the summary cap. \
                     For paged text retrieval, query ANY_TEXT in the same layout from offset=0 \
                     and follow next_offset. {query_hint}"
                );
                // Show the notice before the compact JSON's potentially large text array.
                let texts_pos = obj.keys().position(|key| key == "texts").unwrap_or(obj.len());
                obj.shift_insert(texts_pos, "hint".into(), serde_json::Value::String(hint));
            } else {
                obj.insert("hint".into(), serde_json::Value::String(query_hint.to_owned()));
            }
        }
        if let Some(csv) = fields {
            let wanted: HashSet<&str> = csv
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if !wanted.is_empty() {
                let keep_degraded =
                    wanted.contains("degraded_reasons") || wanted.contains("degraded_hints");
                // entity_count_basis is constant-size bookkeeping for every
                // count-ish statistic (visible_entities/entity_types/layers_counts);
                // like the *_total keys it must survive projection or the counts
                // lose their counting-universe documentation
                obj.retain(|k, _| {
                    k == "ok"
                        || k == "doc_id"
                        || k == "entity_count_basis"
                        || k.ends_with("_truncated")
                        || k.ends_with("_total")
                        || wanted.contains(k.as_str())
                        || (keep_degraded && (k == "degraded_reasons" || k == "degraded_hints"))
                });
            }
        }
    }
    val
}

pub fn attach_frames_to_inspect_obj(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    fr: &batch_frames::FramesOutput,
) {
    obj.insert("multi_frame".into(), serde_json::Value::Bool(fr.frame_count > 1));
    let mut frames_map = serde_json::Map::new();
    frames_map.insert("frame_count".into(), serde_json::json!(fr.frame_count));
    frames_map.insert(
        "total_frames_detected".into(),
        serde_json::json!(fr.total_frames_detected),
    );
    frames_map.insert(
        "frames_truncated".into(),
        serde_json::json!(fr.frames_truncated),
    );
    if fr.sub_views_truncated {
        frames_map.insert("sub_views_truncated".into(), serde_json::json!(true));
    }
    if fr.total_sub_views_detected > 0 {
        frames_map.insert(
            "total_sub_views_detected".into(),
            serde_json::json!(fr.total_sub_views_detected),
        );
    }
    if fr.degradation.degraded {
        frames_map.insert("degraded".into(), serde_json::json!(true));
        frames_map.insert(
            "degraded_reasons".into(),
            serde_json::json!(fr.degradation.degraded_reasons),
        );
        obj.insert("degraded".into(), serde_json::json!(true));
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
    frames_map.insert("frames".into(), serde_json::json!(fr.frames));
    obj.insert("frames".into(), serde_json::Value::Object(frames_map));
    if !fr.sub_views.is_empty() {
        obj.insert("sub_views".into(), serde_json::json!(fr.sub_views));
    }
}

// Recovery hints are copyable across shells. Only print conventional layout
// names literally; uncommon names need the user's shell-specific quoting.
fn inspect_recovery_layout_arg(layout: &str) -> String {
    if !layout.starts_with('-')
        && layout.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | '(' | ')' | '\'')
        })
    {
        format!(" --layout \"{layout}\"")
    } else {
        " --layout \"REPLACE WITH EXACT LAYOUT NAME\"".to_string()
    }
}

/// Apply an explicit `--budget-tokens N` cap to a serialized `inspect` JSON object without altering
/// default JSON field types when `--budget-tokens` is omitted. Prunes in reverse agent priority:
/// duplicate frame payloads / dynamic_fields -> dims -> texts -> callouts/verticals -> tables ->
/// design_notes, always preserving `title_block`, bboxes, `degraded_reasons`, `calibrated_scale`,
/// `other_layouts`, and lossless `retrieval_hints`.
pub fn apply_inspect_token_budget(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    budget_tokens: usize,
    file_hint: &str,
) {
    if budget_tokens == 0 {
        return;
    }
    // Explicit-layout recovery must not switch to the default tab. Leave auto
    // recovery alone: auto Model may also collect certain paper-layout fields.
    let explicit_layout = obj.get("layout_selection_reason").and_then(serde_json::Value::as_str)
        == Some("explicit_arg");
    let layout_arg = obj
        .get("active_layout")
        .filter(|_| explicit_layout)
        .and_then(serde_json::Value::as_str)
        .filter(|layout| !layout.is_empty() && !layout.eq_ignore_ascii_case("all"))
        .map_or_else(String::new, inspect_recovery_layout_arg);
    let max_bytes = budget_tokens.saturating_mul(4).max(1024);
    let cur_len = |m: &serde_json::Map<String, serde_json::Value>| -> usize {
        json_byte_len(m)
    };
    if cur_len(obj) <= max_bytes {
        return;
    }

    let mut pruned: Vec<String> = Vec::new();
    let mut hints: BTreeMap<String, String> = BTreeMap::new();

    // Step 1: Drop redundant copies inside frames[] (preserving design_note_indices & compact frame meta)
    // and dynamic_fields.
    if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
        if let Some(arr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut()) {
            let mut stripped_notes = false;
            let mut stripped_tb = false;
            for f in arr.iter_mut() {
                if let Some(fm) = f.as_object_mut() {
                    if fm.remove("design_notes").is_some() {
                        stripped_notes = true;
                    }
                    if fm.remove("matched_title_block").is_some() {
                        stripped_tb = true;
                    }
                }
            }
            if stripped_notes {
                pruned.push("frames[].design_notes".to_string());
                hints.insert(
                    "frames[].design_notes".to_string(),
                    "Use top-level design_notes indexed by frames[].design_note_indices".to_string(),
                );
            }
            if stripped_tb {
                pruned.push("frames[].matched_title_block".to_string());
            }
        }
    }
    if cur_len(obj) > max_bytes {
        if obj
            .get("dynamic_fields")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
        {
            obj.insert("dynamic_fields".into(), serde_json::json!([]));
            pruned.push("dynamic_fields".to_string());
        }
    }

    // Step 2: Progressively prune bulky arrays (including ole_tables) -> design_notes
    let steps: &[(&str, &str, Option<&str>)] = &[
        (
            "ole_tables",
            "",
            Some("inspect \"{file}\" --fields ole_tables --full --json"),
        ),
        ("stitched_tables", "", None),
        ("diagonal_headers", "", None),
        (
            "dims",
            "dims_truncated",
            Some("query \"{file}\" --type DIMENSION --offset 0 --limit 200 --json"),
        ),
        (
            "texts",
            "texts_truncated",
            Some("query \"{file}\" --type ANY_TEXT --offset 0 --limit 200 --json"),
        ),
        ("callout_clusters", "callout_clusters_truncated", None),
        ("vertical_labels", "", None),
        (
            "native_tables",
            "",
            Some("query \"{file}\" --type ACAD_TABLE_CELL --offset 0 --limit 200 --json"),
        ),
        (
            "grid_tables",
            "grid_tables_truncated",
            Some("inspect \"{file}\" --fields grid_tables --full --json"),
        ),
        (
            "design_notes",
            "",
            Some("inspect \"{file}\" --fields design_notes --full --json"),
        ),
    ];

    // Track live native_tables length so frames[].table_indices (which packs
    // `0..native_len` followed by `native_len + grid_idx`) stays synchronized and
    // free of dangling indices when native_tables or grid_tables are pruned (#7.3).
    let mut cur_native_len = obj
        .get("native_tables")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    for &(field, trunc_flag, hint_tpl) in steps {
        if cur_len(obj) <= max_bytes {
            break;
        }
        let cur_n = obj
            .get(field)
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if cur_n == 0 {
            continue;
        }
        // First try halving down to a small preview (min 5), then empty if still over budget.
        for &target in &[cur_n / 3, 5usize, 0usize] {
            if cur_len(obj) <= max_bytes {
                break;
            }
            if target < cur_n {
                if let Some(arr) = obj.get_mut(field).and_then(|v| v.as_array_mut()) {
                    arr.truncate(target);
                }
                if field == "native_tables" {
                    let prev_native_len = cur_native_len;
                    cur_native_len = target;
                    if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
                        if let Some(farr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut()) {
                            for f in farr.iter_mut() {
                                if let Some(idxs) = f
                                    .as_object_mut()
                                    .and_then(|fm| fm.get_mut("table_indices"))
                                    .and_then(|v| v.as_array_mut())
                                {
                                    let mut remapped = Vec::with_capacity(idxs.len());
                                    for v in idxs.iter() {
                                        if let Some(idx_u64) = v.as_u64() {
                                            let idx = idx_u64 as usize;
                                            if idx < prev_native_len {
                                                if idx < target {
                                                    remapped.push(serde_json::json!(idx));
                                                }
                                            } else {
                                                let grid_idx = idx - prev_native_len;
                                                remapped.push(serde_json::json!(target + grid_idx));
                                            }
                                        }
                                    }
                                    *idxs = remapped;
                                }
                            }
                        }
                    }
                } else if field == "grid_tables" {
                    let native_len = cur_native_len;
                    if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
                        if let Some(farr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut()) {
                            for f in farr.iter_mut() {
                                if let Some(idxs) = f
                                    .as_object_mut()
                                    .and_then(|fm| fm.get_mut("table_indices"))
                                    .and_then(|v| v.as_array_mut())
                                {
                                    idxs.retain(|v| {
                                        v.as_u64().is_some_and(|idx_u64| {
                                            let idx = idx_u64 as usize;
                                            idx < native_len || (idx - native_len) < target
                                        })
                                    });
                                }
                            }
                        }
                    }
                } else if field == "design_notes" {
                    // Synchronize frames[].design_note_indices so zero out-of-bounds indices survive!
                    if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
                        if let Some(farr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut()) {
                            for f in farr.iter_mut() {
                                if let Some(idxs) = f
                                    .as_object_mut()
                                    .and_then(|fm| fm.get_mut("design_note_indices"))
                                    .and_then(|v| v.as_array_mut())
                                {
                                    idxs.retain(|v| {
                                        v.as_u64().is_some_and(|idx| (idx as usize) < target)
                                    });
                                }
                            }
                        }
                    }
                    if target == 0 {
                        hints.insert(
                            "frames[].design_notes".to_string(),
                            format!(
                                "maiyulao-cad inspect \"{file_hint}\" --fields design_notes --full --json"
                            ),
                        );
                    }
                }
                if !trunc_flag.is_empty() {
                    obj.insert(trunc_flag.into(), serde_json::Value::Bool(true));
                }
                if !pruned.iter().any(|p| p == field) {
                    pruned.push(field.to_string());
                }
                if let Some(tpl) = hint_tpl {
                    hints.insert(
                        field.to_string(),
                        format!("maiyulao-cad {}{layout_arg}", tpl.replace("{file}", file_hint)),
                    );
                }
            }
        }
    }

    // Step 3: If still over budget, prune optional v7 enrichments, secondary count maps, and bulky raw title_block arrays
    // while strictly preserving title_block structured fields, bboxes, degraded_reasons, calibrated_scale,
    // and interactive elicitation/context_applied contracts.
    for opt_field in [
        "dynamic_blocks",
        "evaluated_fields",
        "vertical_classes",
        "annotative_scale",
        "exploded_stroke_text",
        "upstream_metadata",
        "vba_scan",
        "underlays",
        "context_applied",
    ] {
        if cur_len(obj) <= max_bytes {
            break;
        }
        if obj.shift_remove(opt_field).is_some() {
            pruned.push(opt_field.to_string());
        }
    }
    // Never silently drop `"elicitation"` under tight token budgets; instead compact it to
    // `{compact, question_ids, recommended}` (~120 bytes) so the agent still knows which
    // ambiguities need confirmation while honoring `--budget-tokens`.
    if cur_len(obj) > max_bytes {
        if let Some(questions) = obj
            .get("elicitation")
            .and_then(|e| e.get("questions"))
            .and_then(|q| q.as_array())
        {
            let mut ids = Vec::with_capacity(questions.len());
            let mut rec = serde_json::Map::new();
            for q in questions {
                if let Some(id) = q.get("id").and_then(|v| v.as_str()) {
                    ids.push(serde_json::Value::String(id.to_string()));
                    if let Some(val) = q
                        .get("recommended_option")
                        .and_then(|r| r.get("value"))
                        .cloned()
                    {
                        rec.insert(id.to_string(), val);
                    }
                }
            }
            obj.insert(
                "elicitation".into(),
                serde_json::json!({
                    "compact": true,
                    "question_ids": ids,
                    "recommended": rec,
                }),
            );
            pruned.push("elicitation_details".to_string());
        }
    }
    for map_field in ["layers_counts", "aci_counts", "entity_types"] {
        if cur_len(obj) <= max_bytes {
            break;
        }
        if obj
            .get(map_field)
            .and_then(|v| v.as_object())
            .is_some_and(|m| !m.is_empty())
        {
            obj.insert(map_field.into(), serde_json::json!({}));
            pruned.push(map_field.to_string());
        }
    }
    for sub in ["raw_rows", "title_block_raw_cells", "grid"] {
        if cur_len(obj) <= max_bytes {
            break;
        }
        if let Some(tb_obj) = obj.get_mut("title_block").and_then(|v| v.as_object_mut()) {
            if tb_obj
                .get(sub)
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
            {
                tb_obj.insert(sub.into(), serde_json::json!([]));
                pruned.push(format!("title_block.{sub}"));
            }
        }
    }
    if cur_len(obj) > max_bytes {
        if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
            if let Some(farr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut()) {
                let mut stripped_sv = false;
                for f in farr.iter_mut() {
                    if let Some(fm) = f.as_object_mut() {
                        if fm
                            .get("sub_views")
                            .and_then(|v| v.as_array())
                            .is_some_and(|a| !a.is_empty())
                        {
                            fm.insert("sub_views".into(), serde_json::json!([]));
                            stripped_sv = true;
                        }
                    }
                }
                if stripped_sv {
                    pruned.push("frames[].sub_views".to_string());
                }
            }
        }
    }

    // Step 4: If still over max_bytes, compact zero-information boilerplate / empty secondary containers
    // while strictly preserving core agent invariants:
    // (`ok`, `doc_id`, `active_layout`, `bbox`, `sheet_bbox`, `extents_bbox`, `title_block`,
    //  `degraded`, `degraded_reasons`, `needs_oda_fallback`, `calibrated_scale`, `other_layouts`,
    //  `frames`, `design_notes`, `budget_tokens`, `budget_pruned`, `retrieval_hints`).
    const PROTECTED_KEYS: &[&str] = &[
        "ok",
        "doc_id",
        "multi_layout",
        "layout_count",
        "layouts_inspected",
        "active_layout",
        "bbox",
        "sheet_bbox",
        "extents_bbox",
        "title_block",
        "degraded",
        "degraded_reasons",
        "degraded_hints",
        "needs_oda_fallback",
        "calibrated_scale",
        "other_layouts",
        "frames",
        "design_notes",
        "budget_tokens",
        "budget_pruned",
        "retrieval_hints",
    ];
    if cur_len(obj) > max_bytes {
        // 4a. Drop redundant boilerplate / duplicate diagnostics
        for drop_k in ["hint", "warning_samples", "warning_counts", "layouts"] {
            if cur_len(obj) <= max_bytes {
                break;
            }
            if obj.shift_remove(drop_k).is_some() {
                pruned.push(drop_k.to_string());
            }
        }
    }
    if cur_len(obj) > max_bytes {
        // 4b. Drop empty arrays/objects/nulls on non-protected secondary fields
        let empty_keys: Vec<String> = obj
            .iter()
            .filter(|(k, v)| {
                !PROTECTED_KEYS.contains(&k.as_str())
                    && (v.is_null()
                        || v.as_array().is_some_and(|a| a.is_empty())
                        || v.as_object().is_some_and(|m| m.is_empty()))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in empty_keys {
            if cur_len(obj) <= max_bytes {
                break;
            }
            obj.shift_remove(&k);
        }
    }
    if cur_len(obj) > max_bytes {
        // 4c. Drop redundant zero/false auxiliary flags on non-protected fields
        let zero_keys: Vec<String> = obj
            .iter()
            .filter(|(k, v)| {
                !PROTECTED_KEYS.contains(&k.as_str())
                    && (v.as_bool() == Some(false) || v.as_u64() == Some(0))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in zero_keys {
            if cur_len(obj) <= max_bytes {
                break;
            }
            obj.shift_remove(&k);
        }
    }
    if cur_len(obj) > max_bytes {
        // 4d. Compact verbose `probe` sub-object to non-zero diagnostics + version/size
        if let Some(probe_obj) = obj.get_mut("probe").and_then(|v| v.as_object_mut()) {
            probe_obj.retain(|k, v| {
                matches!(k.as_str(), "version_code" | "file_size_bytes")
                    || v.as_bool() == Some(true)
                    || v.as_u64().is_some_and(|n| n > 0)
                    || v.as_array().is_some_and(|a| !a.is_empty())
            });
        }
    }

    if !pruned.is_empty() {
        obj.insert("budget_tokens".into(), serde_json::json!(budget_tokens));
        obj.insert("budget_pruned".into(), serde_json::json!(pruned));
        if !hints.is_empty() {
            // Keep lossless retrieval hints compact so metadata itself never blows the budget
            let hints_val = serde_json::json!(hints);
            let hints_bytes = serde_json::to_string(&hints_val).map(|s| s.len()).unwrap_or(0);
            if cur_len(obj).saturating_add(hints_bytes) <= max_bytes {
                obj.insert("retrieval_hints".into(), hints_val);
            } else {
                let short_file = Path::new(file_hint)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(file_hint);
                let fields_csv: Vec<&str> = hints
                    .keys()
                    .map(String::as_str)
                    .filter(|k| !k.contains('['))
                    .collect();
                let mut compact_hints = BTreeMap::new();
                if !fields_csv.is_empty() {
                    compact_hints.insert(
                        "reload".to_string(),
                        format!(
                            "inspect \"{short_file}\" --fields {} --full --json{layout_arg}",
                            fields_csv.join(",")
                        ),
                    );
                } else if let Some((k, v)) = hints.into_iter().next() {
                    compact_hints.insert(k, v);
                }
                obj.insert("retrieval_hints".into(), serde_json::json!(compact_hints));
            }
        }
    }
}

/// Apply a single total `--budget-tokens` budget across a `--layout all` inspect envelope
/// (`layouts_inspected` + top-level document enrichments such as `evaluated_fields`,
/// `dynamic_blocks`, `upstream_metadata`) so CLI and MCP stay structurally identical and bounded.
pub fn apply_multi_layout_inspect_token_budget(
    root_inspect: &mut serde_json::Map<String, serde_json::Value>,
    budget_tokens: usize,
    file_hint: &str,
) {
    if budget_tokens == 0 {
        return;
    }
    let max_bytes = budget_tokens.saturating_mul(4).max(1024);
    if json_byte_len(root_inspect) <= max_bytes {
        return;
    }
    // 1. Prune top-level bulky enrichments first so layouts keep as much room as possible.
    apply_inspect_token_budget(root_inspect, budget_tokens, file_hint);
    if json_byte_len(root_inspect) <= max_bytes {
        return;
    }
    // 2. Fairly split remaining budget across each inspected layout without a 512-token floor.
    if let Some(arr) = root_inspect
        .get_mut("layouts_inspected")
        .and_then(|v| v.as_array_mut())
    {
        let n = arr.len().max(1);
        let per = (budget_tokens / n).max(64);
        for item in arr.iter_mut() {
            if let Some(m) = item.as_object_mut() {
                apply_inspect_token_budget(m, per, file_hint);
            }
        }
    }
    // 3. Final pass on root to ensure top-level `budget_tokens` reflects the overall constraint.
    if json_byte_len(root_inspect) > max_bytes {
        apply_inspect_token_budget(root_inspect, budget_tokens, file_hint);
    }
}

pub(crate) fn is_single_numeric_token_char(s: &str) -> bool {
    let mut cs = s.trim().chars();
    let Some(c) = cs.next() else {
        return false;
    };
    cs.next().is_none()
        && (c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | ':' | 'm' | 'M' | '%'))
}

pub(crate) fn looks_like_stitched_numeric_value(s: &str) -> bool {
    let digits = s.chars().filter(|c| c.is_ascii_digit()).count();
    if digits < 2 || s.len() < 3 || s.len() > 24 {
        return false;
    }
    let body = s.trim_end_matches(|c| matches!(c, 'm' | 'M' | '%'));
    if body.is_empty() {
        return false;
    }
    let first = body.chars().next().unwrap_or('\0');
    if !(first.is_ascii_digit() || first == '+' || first == '-') {
        return false;
    }
    let dot_cnt = body.matches('.').count();
    let colon_cnt = body.matches(':').count();
    dot_cnt <= 1
        && colon_cnt <= 1
        && (dot_cnt == 1 || colon_cnt == 1 || digits >= 3)
        && body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | ':'))
}

#[inline]
pub(crate) fn is_stitchable_text_etype(etype: &str) -> bool {
    matches!(
        etype,
        "TEXT" | "MTEXT" | "ATTRIB" | "ACAD_PROXY_TEXT"
    )
}

pub(crate) fn collect_stitched_numeric_tokens(texts: &[TextItem]) -> (Vec<bool>, Vec<TextItem>) {
    collect_stitched_with(texts, |item, _| item)
}

pub(crate) fn collect_stitched_with<T>(
    texts: &[TextItem],
    mut emit: impl FnMut(TextItem, &[usize]) -> T,
) -> (Vec<bool>, Vec<T>) {
    let mut single_indices: Vec<usize> = texts
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            (is_stitchable_text_etype(&t.etype)
                && t.height.abs() > 1e-6
                && is_single_numeric_token_char(&t.text))
            .then_some(i)
        })
        .collect();
    let mut consumed = vec![false; texts.len()];
    let mut added = Vec::new();
    if single_indices.len() < 3 {
        return (consumed, added);
    }
    single_indices.sort_by(|&a, &b| {
        texts[a]
            .x
            .total_cmp(&texts[b].x)
            .then_with(|| texts[a].y.total_cmp(&texts[b].y))
            .then_with(|| texts[a].handle.cmp(&texts[b].handle))
    });
    let compatible = |a: usize, b: usize| -> Option<(f64, f64)> {
        let ta = &texts[a];
        let tb = &texts[b];
        if !tb.layer.eq_ignore_ascii_case(&ta.layer) {
            return None;
        }
        let ha = ta.height.abs();
        let hb = tb.height.abs();
        if hb < ha * 0.82 || hb > ha * 1.22 {
            return None;
        }
        let h_avg = 0.5 * (ha + hb);
        let d = (tb.x - ta.x).hypot(tb.y - ta.y);
        if d >= h_avg * 0.08 && d <= h_avg * 2.25 {
            Some((d, h_avg))
        } else {
            None
        }
    };
    let window_for = |curr: usize| -> &[usize] {
        let x0 = texts[curr].x;
        let span = texts[curr].height.abs() * 3.6;
        let lo = single_indices.partition_point(|&idx| texts[idx].x < x0 - span);
        let hi = single_indices.partition_point(|&idx| texts[idx].x <= x0 + span);
        &single_indices[lo..hi]
    };

    for &i in &single_indices {
        if consumed[i] {
            continue;
        }
        let mut best_j: Option<(usize, f64)> = None;
        for &j in window_for(i) {
            if j == i || consumed[j] {
                continue;
            }
            if let Some((d, _)) = compatible(i, j) {
                if best_j.is_none_or(|(_, bd)| d < bd) {
                    best_j = Some((j, d));
                }
            }
        }
        let Some((j, d0)) = best_j else {
            continue;
        };
        let mut ux = (texts[j].x - texts[i].x) / d0;
        let mut uy = (texts[j].y - texts[i].y) / d0;
        let flip = ux < -0.1 || (ux.abs() <= 0.1 && uy < 0.0);
        if flip {
            ux = -ux;
            uy = -uy;
        }
        let (mut head, mut tail) = if flip { (j, i) } else { (i, j) };
        let mut front = vec![head];
        let mut back = vec![tail];
        let mut in_chain: HashSet<usize> = [i, j].into_iter().collect();
        let mut sep_cnt = [i, j]
            .iter()
            .filter(|&&idx| matches!(texts[idx].text.trim(), "." | ":"))
            .count();

        let step_dir = |from: usize, to: usize, d: f64| -> (f64, f64) {
            ((texts[to].x - texts[from].x) / d, (texts[to].y - texts[from].y) / d)
        };
        let pick_neighbor = |curr: usize,
                             anchor: usize,
                             cur_dir: (f64, f64),
                             forbid_unit: bool,
                             sep_cnt: usize,
                             in_chain: &HashSet<usize>|
         -> Option<(usize, (f64, f64))> {
            let mut best: Option<(usize, f64, (f64, f64))> = None;
            for &k in window_for(curr) {
                if consumed[k] || in_chain.contains(&k) {
                    continue;
                }
                let Some((d, h_avg)) = compatible(curr, k) else {
                    continue;
                };
                let kt = texts[k].text.trim();
                if forbid_unit && matches!(kt, "m" | "M" | "%") {
                    continue;
                }
                if matches!(kt, "." | ":") && sep_cnt >= 1 {
                    continue;
                }
                let step_u = step_dir(curr, k, d);
                let dot = step_u.0 * cur_dir.0 + step_u.1 * cur_dir.1;
                if dot < 0.20 {
                    continue;
                }
                let cx = texts[k].x - texts[anchor].x;
                let cy = texts[k].y - texts[anchor].y;
                let clen = cx.hypot(cy);
                if clen > 1e-6 && ((cx / clen) * step_u.0 + (cy / clen) * step_u.1) < 0.0 {
                    continue;
                }
                let score = d + (1.0 - dot) * (0.65 * h_avg);
                if best.is_none_or(|(_, bs, _)| score < bs) {
                    best = Some((k, score, step_u));
                }
            }
            best.map(|(k, _, u)| (k, u))
        };

        let mut fwd_dir = (ux, uy);
        while front.len() + back.len() < 24 {
            if matches!(texts[tail].text.trim(), "m" | "M" | "%") {
                break;
            }
            let Some((nk, step_u)) =
                pick_neighbor(tail, head, fwd_dir, false, sep_cnt, &in_chain)
            else {
                break;
            };
            if matches!(texts[nk].text.trim(), "." | ":") {
                sep_cnt += 1;
            }
            in_chain.insert(nk);
            back.push(nk);
            tail = nk;
            let nx = 0.55 * fwd_dir.0 + 0.45 * step_u.0;
            let ny = 0.55 * fwd_dir.1 + 0.45 * step_u.1;
            let nl = nx.hypot(ny).max(1e-9);
            fwd_dir = (nx / nl, ny / nl);
        }
        let mut back_dir = (-ux, -uy);
        while front.len() + back.len() < 24 {
            if matches!(texts[head].text.trim(), "+" | "-") {
                break;
            }
            let Some((pk, step_u)) =
                pick_neighbor(head, tail, back_dir, true, sep_cnt, &in_chain)
            else {
                break;
            };
            if matches!(texts[pk].text.trim(), "." | ":") {
                sep_cnt += 1;
            }
            in_chain.insert(pk);
            front.push(pk);
            head = pk;
            let nx = 0.55 * back_dir.0 + 0.45 * step_u.0;
            let ny = 0.55 * back_dir.1 + 0.45 * step_u.1;
            let nl = nx.hypot(ny).max(1e-9);
            back_dir = (nx / nl, ny / nl);
        }

        front.reverse();
        front.extend(back);
        if front.len() < 3 {
            continue;
        }
        let f0 = &texts[front[0]];
        let f1 = &texts[front[front.len() - 1]];
        let cdx = f1.x - f0.x;
        let cdy = f1.y - f0.y;
        let clen = cdx.hypot(cdy).max(1e-9);
        let cu_x = cdx / clen;
        let cu_y = cdy / clen;
        if cu_x < -0.1 || (cu_x.abs() <= 0.1 && cu_y < 0.0) {
            front.reverse();
        }
        let joined: String = front.iter().map(|&k| texts[k].text.trim()).collect();
        if !looks_like_stitched_numeric_value(&joined) {
            continue;
        }
        let first = &texts[front[0]];
        let last = &texts[front[front.len() - 1]];
        for &k in &front {
            consumed[k] = true;
        }
        let stitched_vb = match (first.visual_bbox, last.visual_bbox) {
            (Some(a), Some(b)) => Some([
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]),
            (a, b) => a.or(b),
        };
        added.push(emit(TextItem {
            x: first.x,
            y: first.y,
            cx: 0.5 * (first.cx + last.cx),
            cy: 0.5 * (first.cy + last.cy),
            text: joined,
            etype: "STITCHED_TOKEN".to_string(),
            layer: first.layer.clone(),
            aci: first.aci,
            rgb: first.rgb,
            height: first.height,
            handle: first.handle.clone(),
            visual_bbox: stitched_vb,
        }, &front));
    }
    (consumed, added)
}

pub(crate) fn stitch_collinear_numeric_tokens(texts: &mut Vec<TextItem>) {
    let (consumed, added) = collect_stitched_numeric_tokens(texts);
    if added.is_empty() {
        return;
    }
    let mut kept: Vec<TextItem> = texts
        .drain(..)
        .enumerate()
        .filter_map(|(i, t)| (!consumed[i]).then_some(t))
        .collect();
    kept.extend(added);
    kept.sort_by(|a, b| {
        b.y.total_cmp(&a.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    *texts = kept;
}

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

/// Generic, zero-domain spatial callout clustering for vertically stacked / leader-bar annotations
/// (e.g. two-line equipment callouts split across separate TEXT/MULTILEADER entities or layers).
/// Strictly excludes table cells, title blocks, design notes, single-char vertical labels,
/// and long vertical lists/legends (>= 5 unbarred rows).
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_callout_clusters_rs(
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    texts: &[TextItem],
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    title_block: Option<&TitleBlockInfo>,
    design_notes: &[DesignNoteBlock],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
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
        let (rx0, ry0) = if do_rot { rot_xy(x0, y0, cos_a, sin_a) } else { (x0, y0) };
        let (rx1, ry1) = if do_rot { rot_xy(x1, y1, cos_a, sin_a) } else { (x1, y1) };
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
            EntityType::Polyline2D(p) if p.vertices.len() <= 32 => {
                for w in p.vertices.windows(2) {
                    push_seg(w[0].location.x, w[0].location.y, w[1].location.x, w[1].location.y);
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
        native_tables,
        grid_tables,
        title_block,
        design_notes,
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

