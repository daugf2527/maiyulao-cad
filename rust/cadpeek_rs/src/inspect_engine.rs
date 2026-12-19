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
    transform,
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

mod context;
mod diagnostics;
mod entity_extract;
mod layout_analysis;
mod table_extract;

pub(crate) use context::{resolve_primary_style_font, DocViewContext, EntityRow, Rotation2D};
use context::{mat2d_to_array, BlockWalkFrame, BlockWalkSink, ExtractionAccum};
use diagnostics::{collect_inspect_diagnostics, DiagnosticsInput};
use entity_extract::{
    extract_block_attrib, extract_block_const_attdef, extract_block_insert_attribs,
    extract_block_mtext, extract_block_multileader, extract_block_proxy_or_tarch,
    extract_block_text, extract_block_tolerance, extract_paperspace_insert_attribs,
    extract_paperspace_mtext, extract_paperspace_text, extract_top_insert_attribs,
    extract_top_mtext, extract_top_multileader, extract_top_proxy_or_tarch, extract_top_text,
    extract_top_tolerance, record_positioned_warning, record_raster_image_warning,
    EntityStyleMeta,
};
use layout_analysis::{
    analyze_layout_semantics, apply_wipeout_and_xref_texts, LayoutAnalysisInput,
};
use scene_ir::SceneMat2D;
use table_extract::{extract_table_entity, TableOutputSink, TablePlacement};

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
            auto_rotate,
            include_occluded,
            retain_rows: true,
            discover_paper: true,
            tb_aliases,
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
    let selected = parse_fields_set(opts.fields);
    let wants = |key: &str| selected.as_ref().is_none_or(|set| set.contains(key));
    let frames = wants("frames");
    let rows = opts.include_entities && wants("entity_rows");
    let discover_paper =
        opts.single_layout && (wants("paper_layouts_summary") || wants("other_layouts"));
    let mut res = inspect_with_rows(
        file,
        &cached.doc,
        cached.probe.clone(),
        InspectRunOptions {
            layout_arg: opts.layout,
            auto_rotate: opts.rotate,
            include_occluded: opts.include_occluded,
            retain_rows: rows || frames,
            discover_paper,
            tb_aliases: opts.tb_aliases,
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
    Ok((res, detected))
}

struct InspectRunOptions<'a> {
    layout_arg: &'a str,
    auto_rotate: bool,
    include_occluded: bool,
    retain_rows: bool,
    discover_paper: bool,
    tb_aliases: Option<Arc<cad_protocol::TitleBlockAliasMap>>,
}

/// Thin delegation to [`SceneMat2D::apply`] (zero hand-rolled affine math).
#[inline]
fn affine_apply(m: SceneMat2D, x: f64, y: f64) -> (f64, f64) {
    m.apply(x, y)
}

/// Recursive block-annotation walker (TEXT/MTEXT/ATTRIB/constant ATTDEF/MULTILEADER/TOLERANCE/
/// TABLE/DIMENSION/proxy/TArch + nested INSERT with per-cell XCLIP).
fn collect_block_annotations(
    ctx: &DocViewContext<'_>,
    bname: &str,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    if *sink.visit_budget == 0 || bname.is_empty() {
        return;
    }
    *sink.visit_budget -= 1;
    let Some(br) = cad_kernel::resolve_block_record(ctx.doc, bname) else {
        return;
    };
    sink.stack.push(bname.to_string());
    for &h in ctx.sort_index.handle_view(br.handle, &br.entity_handles).iter() {
        if crate::mcp_stdio::request_cancelled() {
            break;
        }
        let Some(be) = ctx.doc.get_entity(h) else {
            continue;
        };
        let eff_ly =
            DocViewContext::effective_entity_layer(&be.common().layer, frame.parent_layer, frame.depth);
        if !DocViewContext::effective_entity_visible(be, eff_ly, frame.layer_states) {
            continue;
        }
        let Some((anno_dx, anno_dy)) = crate::scene_ir::evaluate_entity_annotative_shift(
            ctx.doc,
            be,
            ctx.anno_active_scale_name.as_str(),
        ) else {
            continue;
        };
        let parent_mat = if anno_dx != 0.0 || anno_dy != 0.0 {
            frame.parent_mat.mul(&SceneMat2D {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                tx: anno_dx,
                ty: anno_dy,
            })
        } else {
            frame.parent_mat
        };
        let sc = parent_mat.scale_est();
        let ly = eff_ly.to_string();
        let (aci, rgb) = DocViewContext::resolve_effective_entity_color(
            be.common().color,
            eff_ly,
            frame.layer_states,
            frame.parent_color,
        );
        let h_hex = Some(format!("{:X}", be.common().handle.value()));
        let meta = EntityStyleMeta {
            layer: ly.clone(),
            aci,
            rgb,
            handle: h_hex.clone(),
        };

        match be {
            EntityType::Text(t) => extract_block_text(ctx, t, meta, parent_mat, frame, sink),
            EntityType::MText(m) => extract_block_mtext(ctx, m, meta, parent_mat, frame, sink),
            EntityType::AttributeEntity(att) => {
                extract_block_attrib(ctx, att, meta, parent_mat, frame, sink)
            }
            EntityType::AttributeDefinition(attdef) => {
                extract_block_const_attdef(ctx, attdef, meta, parent_mat, frame, sink)
            }
            EntityType::MultiLeader(ml) => {
                extract_block_multileader(ctx, ml, meta, parent_mat, frame, sink)
            }
            EntityType::Tolerance(tol) => {
                extract_block_tolerance(ctx, tol, meta, parent_mat, frame, sink)
            }
            EntityType::Table(tb) => {
                let placement = TablePlacement {
                    layer: &ly,
                    aci,
                    rgb,
                    mat: parent_mat,
                    rotation: frame.rotation,
                    space_tag: frame.space_tag,
                };
                let mut tsink = TableOutputSink {
                    out_texts: sink.texts,
                    out_tables: sink.tables,
                    non_finite_table_count: sink.table_non_finite_bbox_count,
                };
                extract_table_entity(ctx, be, tb, &placement, &mut tsink);
            }
            EntityType::Dimension(d) => {
                let base = d.base();
                if let Some((mw_x, mw_y)) = crate::dimension_text_middle_wcs(base) {
                    let (wx, wy) = parent_mat.apply(mw_x, mw_y);
                    if frame.in_clip(wx, wy) {
                        if let Some(item) = build_dim_item_rs(
                            ctx.doc,
                            d,
                            mat2d_to_array(parent_mat),
                            sc,
                            frame.rotation.do_rot,
                            frame.rotation.cos_a,
                            frame.rotation.sin_a,
                            ly,
                            aci,
                            h_hex,
                        ) {
                            sink.dims.push(item);
                        }
                    }
                }
            }
            EntityType::Line(_)
            | EntityType::LwPolyline(_)
            | EntityType::Polyline2D(_)
            | EntityType::Circle(_)
            | EntityType::Arc(_) => {
                if let Some(ref mut anchors_vec) = sink.anchors {
                    if let Some(ref h_str) = h_hex {
                        push_geom_anchors_for_entity(
                            be,
                            h_str,
                            &ly,
                            mat2d_to_array(parent_mat),
                            frame.rotation.do_rot,
                            frame.rotation.cos_a,
                            frame.rotation.sin_a,
                            anchors_vec,
                        );
                    }
                }
            }
            other if cad_kernel::is_insert(other) => {
                let Some(sub) = cad_kernel::as_insert(other) else {
                    continue;
                };
                extract_block_insert_attribs(ctx, other, sub, &meta, parent_mat, frame, sink);
                let sub_bp = cad_kernel::block_base_point(ctx.doc, &sub.block_name);
                let local_clip = ctx.xclip_index.get(sub);
                let mut next_clips = frame.clips.to_vec();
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
                    *sink.minsert_cells_truncated += 1;
                }
                if cad_kernel::check_block_expand(frame.depth, &sub.block_name, sink.stack)
                    != cad_kernel::BlockExpandGuard::Allow
                {
                    continue;
                }
                for cell in cells {
                    let next_mat = parent_mat.mul(&SceneMat2D::projected(cell.mat4));
                    if let Some(clip) = local_clip {
                        next_clips.truncate(frame.clips.len());
                        next_clips.push(crate::scene_ir::ActiveClip::new(
                            clip.placed(|x, y| affine_apply(next_mat, x, y)),
                            clip.inverted,
                        ));
                    }
                    let next_frame = BlockWalkFrame {
                        layer_states: frame.layer_states,
                        parent_mat: next_mat,
                        parent_layer: &ly,
                        parent_color: (aci, rgb),
                        clips: &next_clips,
                        rotation: frame.rotation,
                        depth: frame.depth + 1,
                        space_tag: frame.space_tag,
                    };
                    collect_block_annotations(ctx, &sub.block_name, &next_frame, sink);
                }
            }
            EntityType::Unknown(_) | EntityType::Extended(_) => {
                extract_block_proxy_or_tarch(ctx, be, &meta, parent_mat, frame, sink);
            }
            _ => {}
        }
    }
    sink.stack.pop();
}

/// Project `*Model_Space` annotations through a PaperSpace `VIEWPORT` (AutoCAD `V6-06`:
/// viewport frame layer visibility never hides projected ModelSpace contents).
fn extract_viewport_model_annotations(
    ctx: &DocViewContext<'_>,
    raw_layout: &str,
    vp: &acadrust::entities::Viewport,
    blk_stack: &mut Vec<String>,
    blk_visit_budget: &mut usize,
    accum: &mut ExtractionAccum,
) {
    if !crate::render::is_renderable_ps_viewport(vp) {
        return;
    }
    let vp_layer_states = ctx.viewport_layer_states(vp);
    let vp_mat = crate::scene_ir::viewport_model_to_paper_mat(vp);
    let rect_poly = vec![
        [vp.center.x - 0.5 * vp.width, vp.center.y - 0.5 * vp.height],
        [vp.center.x + 0.5 * vp.width, vp.center.y - 0.5 * vp.height],
        [vp.center.x + 0.5 * vp.width, vp.center.y + 0.5 * vp.height],
        [vp.center.x - 0.5 * vp.width, vp.center.y + 0.5 * vp.height],
    ];
    let mut vp_clips = vec![crate::scene_ir::ActiveClip::new(rect_poly, false)];
    if let Some(poly) = crate::scene_ir::extract_vp_clip_polygon_paper(ctx.doc, vp) {
        if poly.len() >= 3 {
            vp_clips.push(crate::scene_ir::ActiveClip::new(poly, false));
        }
    }
    let vp_tag = format!("{raw_layout}:VP{}", vp.id);
    let frame = BlockWalkFrame {
        layer_states: &vp_layer_states,
        parent_mat: vp_mat,
        parent_layer: "",
        parent_color: (7, None),
        clips: &vp_clips,
        rotation: ctx.rotation,
        depth: 0,
        space_tag: Some(&vp_tag),
    };
    let mut sink = BlockWalkSink {
        stack: blk_stack,
        referenced_styles: &mut accum.referenced_styles,
        texts: &mut accum.texts,
        dims: &mut accum.dims,
        tables: &mut accum.native_tables,
        anchors: None,
        proxy_banners_filtered: &mut accum.proxy_banners_filtered,
        minsert_cells_truncated: &mut accum.minsert_cells_truncated,
        table_non_finite_bbox_count: &mut accum.table_non_finite_bbox_count,
        visit_budget: blk_visit_budget,
    };
    collect_block_annotations(ctx, "*Model_Space", &frame, &mut sink);
}

/// Stage 1: Traverse active layout entities in sort order, collecting visible entity counts,
/// bounding boxes, `EntityRow`s, annotations, tables, dimensions, and warnings.
fn extract_active_layout_entities(
    ctx: &DocViewContext<'_>,
    raw_layout: &str,
    br_h: Handle,
    ents: &[&EntityType],
    retain_rows: bool,
    blk_visit_budget: &mut usize,
    accum: &mut ExtractionAccum,
) -> Result<(), String> {
    let mut blk_stack: Vec<String> = Vec::new();
    let ordered_ents = ctx.sort_index.entity_view(br_h, ents.into());

    for &e in ordered_ents.iter() {
        crate::cache_version::check_cancelled()?;
        if !raw_layout.eq_ignore_ascii_case("Model") {
            if let EntityType::Viewport(vp) = e {
                extract_viewport_model_annotations(
                    ctx,
                    raw_layout,
                    vp,
                    &mut blk_stack,
                    blk_visit_budget,
                    accum,
                );
            }
        }
        if !entity_is_visible(e, &ctx.layer_states) {
            continue;
        }
        let Some(anno_mat) = crate::scene_ir::evaluate_entity_annotative_mat2d(
            ctx.doc,
            e,
            ctx.anno_active_scale_name.as_str(),
        ) else {
            continue;
        };
        let anno_opt = (!anno_mat.is_identity()).then_some(anno_mat);
        accum.visible_entities += 1;
        let dt = dxftype_name(e);
        let ly = e.common().layer.clone();
        let (aci, rgb) = DocViewContext::resolve_effective_entity_color(
            e.common().color,
            &ly,
            &ctx.layer_states,
            (7, None),
        );
        let h_hex_str = format!("{:X}", e.common().handle.value());
        *accum.entity_types.entry(dt.to_string()).or_insert(0) += 1;
        *accum.layers_counts.entry(ly.clone()).or_insert(0) += 1;
        *accum.aci_counts.entry(aci).or_insert(0) += 1;

        if let Some(eb) = annotated_entity_bbox(
            ctx.doc,
            e,
            &ctx.blk_bboxes,
            &ctx.xclip_index,
            &anno_mat,
            ctx.rotation.cos_a,
            ctx.rotation.sin_a,
            ctx.rotation.do_rot,
        ) {
            accum.boxes.push(eb);
            accum
                .box_is_text
                .push(crate::geometry_core::is_text_like_entity(e));
            accum.entity_rows_total += 1;
            if retain_rows {
                accum.entity_rows.push(EntityRow::from_bbox(
                    h_hex_str.clone(),
                    dt.to_string(),
                    ly.clone(),
                    aci,
                    eb,
                ));
            }
        } else if let EntityType::Spline(sp) = e {
            if let Err(err_code) = crate::curves::trace_spline(sp, |p| p) {
                *accum.spline_error_counts.entry(err_code).or_insert(0) += 1;
            }
        }

        let meta = EntityStyleMeta {
            layer: ly.clone(),
            aci,
            rgb,
            handle: Some(h_hex_str.clone()),
        };

        match e {
            EntityType::Text(t) => extract_top_text(ctx, t, meta, anno_opt, accum),
            EntityType::MText(m) => extract_top_mtext(ctx, m, meta, anno_opt, accum),
            EntityType::MultiLeader(ml) => extract_top_multileader(ctx, ml, meta, accum),
            EntityType::Line(_)
            | EntityType::LwPolyline(_)
            | EntityType::Polyline2D(_)
            | EntityType::Circle(_)
            | EntityType::Arc(_) => {
                push_geom_anchors_for_entity(
                    e,
                    &h_hex_str,
                    &ly,
                    mat2d_to_array(SceneMat2D::identity()),
                    ctx.rotation.do_rot,
                    ctx.rotation.cos_a,
                    ctx.rotation.sin_a,
                    &mut accum.geom_anchors,
                );
            }
            EntityType::Dimension(d) => {
                if let Some(item) = build_dim_item_rs(
                    ctx.doc,
                    d,
                    mat2d_to_array(SceneMat2D::identity()),
                    1.0,
                    ctx.rotation.do_rot,
                    ctx.rotation.cos_a,
                    ctx.rotation.sin_a,
                    ly,
                    aci,
                    Some(h_hex_str),
                ) {
                    accum.dims.push(item);
                }
            }
            EntityType::Table(tb) => {
                let placement = TablePlacement {
                    layer: &ly,
                    aci,
                    rgb,
                    mat: SceneMat2D::identity(),
                    rotation: ctx.rotation,
                    space_tag: None,
                };
                let mut tsink = TableOutputSink {
                    out_texts: &mut accum.texts,
                    out_tables: &mut accum.native_tables,
                    non_finite_table_count: &mut accum.table_non_finite_bbox_count,
                };
                extract_table_entity(ctx, e, tb, &placement, &mut tsink);
            }
            EntityType::Tolerance(tol) => extract_top_tolerance(ctx, tol, meta, accum),
            EntityType::AttributeDefinition(attdef) => {
                // Uninstantiated ATTDEF templates are NOT physical drawing text; keep font style
                // tracking only (still queryable explicitly via `query --type ATTDEF`).
                if !attdef.flags.invisible {
                    accum
                        .referenced_styles
                        .insert(attdef.text_style.to_ascii_lowercase());
                }
            }
            other if cad_kernel::is_insert(other) => {
                let Some(ins) = cad_kernel::as_insert(other) else {
                    continue;
                };
                extract_top_insert_attribs(ctx, other, ins, &h_hex_str, (aci, rgb), accum);
                let bp = cad_kernel::block_base_point(ctx.doc, &ins.block_name);
                let local_clip = ctx.xclip_index.get(ins);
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
                    accum.minsert_cells_truncated += 1;
                }
                if cad_kernel::check_block_expand(0, &ins.block_name, &blk_stack)
                    != cad_kernel::BlockExpandGuard::Allow
                {
                    continue;
                }
                for cell in cells {
                    let mat = SceneMat2D::projected(cell.mat4);
                    let top_clips = local_clip.map(|clip| {
                        crate::scene_ir::ActiveClip::new(
                            clip.placed(|x, y| cell.mat4.apply_xy(x, y)),
                            clip.inverted,
                        )
                    });
                    let frame = BlockWalkFrame {
                        layer_states: &ctx.layer_states,
                        parent_mat: mat,
                        parent_layer: &ly,
                        parent_color: (aci, rgb),
                        clips: top_clips.as_slice(),
                        rotation: ctx.rotation,
                        depth: 1,
                        space_tag: None,
                    };
                    let mut sink = BlockWalkSink {
                        stack: &mut blk_stack,
                        referenced_styles: &mut accum.referenced_styles,
                        texts: &mut accum.texts,
                        dims: &mut accum.dims,
                        tables: &mut accum.native_tables,
                        anchors: Some(&mut accum.geom_anchors),
                        proxy_banners_filtered: &mut accum.proxy_banners_filtered,
                        minsert_cells_truncated: &mut accum.minsert_cells_truncated,
                        table_non_finite_bbox_count: &mut accum.table_non_finite_bbox_count,
                        visit_budget: blk_visit_budget,
                    };
                    collect_block_annotations(ctx, &ins.block_name, &frame, &mut sink);
                }
            }
            EntityType::Viewport(_) => {}
            EntityType::RasterImage(img) => {
                record_raster_image_warning(ctx, img, dt, &ly, accum);
            }
            EntityType::Ole2Frame(_) | EntityType::Underlay(_) | EntityType::Wipeout(_) => {
                record_positioned_warning(ctx, e, dt, &ly, accum);
            }
            EntityType::Solid3D(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::Region(_) => {
                *accum.has_3d.entry(dt.to_string()).or_insert(0) += 1;
                if crate::rich_ir::explode_bridge::explode_acis_or_mline(e).is_empty() {
                    accum.unexploded_acis_count += 1;
                }
            }
            EntityType::Face3D(_)
            | EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_) => {
                *accum.has_3d.entry(dt.to_string()).or_insert(0) += 1;
            }
            EntityType::Unknown(_) | EntityType::Extended(_) => {
                extract_top_proxy_or_tarch(ctx, e, &meta, &h_hex_str, accum);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Stage 5: Discover PaperSpace layout title blocks / tables / notes (and merge into active
/// Model output in `auto`/hybrid mode).
fn collect_paper_layouts_summary(
    ctx: &DocViewContext<'_>,
    layouts: &[LayoutSummary],
    hybrid: bool,
    blk_visit_budget: &mut usize,
    accum: &mut ExtractionAccum,
    sem: &mut layout_analysis::LayoutSemanticResult,
) -> Result<Vec<PaperLayoutSummary>, String> {
    let mut paper_layouts_summary: Vec<PaperLayoutSummary> = Vec::new();
    let id_rot = Rotation2D::identity();

    for ls_sum in layouts {
        crate::cache_version::check_cancelled()?;
        if ls_sum.raw_name.eq_ignore_ascii_case("Model") || ls_sum.entities == 0 {
            continue;
        }
        let ps_ents = layout_entities(ctx.doc, ls_sum.block_handle);
        let mut ps_styles = HashSet::new();
        let mut ps_banners_filtered = 0usize;
        let mut ps_texts: Vec<TextItem> = Vec::new();
        let mut ps_dims: Vec<DimItem> = Vec::new();
        let mut ps_native_tables: Vec<NativeTableItem> = Vec::new();
        let mut ps_boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
        let mut ps_stack: Vec<String> = Vec::new();

        for &pe in &ps_ents {
            crate::cache_version::check_cancelled()?;
            if !entity_is_visible(pe, &ctx.layer_states) {
                continue;
            }
            if let Some(eb) = entity_bbox_rotated_indexed(
                ctx.doc,
                pe,
                &ctx.blk_bboxes,
                Some(&ctx.xclip_index),
                1.0,
                0.0,
                false,
            ) {
                ps_boxes.push(eb);
            }
            let ply = pe.common().layer.clone();
            let (paci, prgb) = DocViewContext::resolve_effective_entity_color(
                pe.common().color,
                &ply,
                &ctx.layer_states,
                (7, None),
            );
            let ph_hex = format!("{:X}", pe.common().handle.value());
            let meta = EntityStyleMeta {
                layer: ply.clone(),
                aci: paci,
                rgb: prgb,
                handle: Some(ph_hex.clone()),
            };
            match pe {
                EntityType::Text(t) => {
                    extract_paperspace_text(ctx, t, meta, &mut ps_styles, &mut ps_texts)
                }
                EntityType::MText(m) => {
                    extract_paperspace_mtext(ctx, m, meta, &mut ps_styles, &mut ps_texts)
                }
                EntityType::Table(tb) => {
                    let placement = TablePlacement {
                        layer: &ply,
                        aci: paci,
                        rgb: prgb,
                        mat: SceneMat2D::identity(),
                        rotation: id_rot,
                        space_tag: Some(&ls_sum.name),
                    };
                    let mut tsink = TableOutputSink {
                        out_texts: &mut ps_texts,
                        out_tables: &mut ps_native_tables,
                        non_finite_table_count: &mut accum.table_non_finite_bbox_count,
                    };
                    extract_table_entity(ctx, pe, tb, &placement, &mut tsink);
                }
                other if cad_kernel::is_insert(other) => {
                    let Some(ins) = cad_kernel::as_insert(other) else {
                        continue;
                    };
                    extract_paperspace_insert_attribs(
                        ctx,
                        other,
                        ins,
                        &ph_hex,
                        (paci, prgb),
                        &mut ps_styles,
                        &mut ps_texts,
                    );
                    let bp = cad_kernel::block_base_point(ctx.doc, &ins.block_name);
                    let local_clip = ctx.xclip_index.get(ins);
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
                        accum.minsert_cells_truncated += 1;
                    }
                    if cad_kernel::check_block_expand(0, &ins.block_name, &ps_stack)
                        != cad_kernel::BlockExpandGuard::Allow
                    {
                        continue;
                    }
                    for cell in cells {
                        let mat = SceneMat2D::projected(cell.mat4);
                        let ps_clips = local_clip.map(|clip| {
                            crate::scene_ir::ActiveClip::new(
                                clip.placed(|x, y| cell.mat4.apply_xy(x, y)),
                                clip.inverted,
                            )
                        });
                        let frame = BlockWalkFrame {
                            layer_states: &ctx.layer_states,
                            parent_mat: mat,
                            parent_layer: &ply,
                            parent_color: (paci, prgb),
                            clips: ps_clips.as_slice(),
                            rotation: id_rot,
                            depth: 1,
                            space_tag: Some(ls_sum.name.as_str()),
                        };
                        let mut sink = BlockWalkSink {
                            stack: &mut ps_stack,
                            referenced_styles: &mut ps_styles,
                            texts: &mut ps_texts,
                            dims: &mut ps_dims,
                            tables: &mut ps_native_tables,
                            anchors: None,
                            proxy_banners_filtered: &mut ps_banners_filtered,
                            minsert_cells_truncated: &mut accum.minsert_cells_truncated,
                            table_non_finite_bbox_count: &mut accum.table_non_finite_bbox_count,
                            visit_budget: blk_visit_budget,
                        };
                        collect_block_annotations(ctx, &ins.block_name, &frame, &mut sink);
                    }
                }
                _ => {}
            }
        }
        if hybrid {
            accum.referenced_styles.extend(ps_styles);
            accum.proxy_banners_filtered += ps_banners_filtered;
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
        });
        if !hybrid {
            continue;
        }
        accum.native_tables.extend(ps_native_tables);
        sem.grid_tables_total += ps_gt_tot;
        if ps_gt_trunc || sem.grid_tables.len() + ps_grid_tables.len() > 64 {
            sem.grid_tables_truncated = true;
        }
        for gt in ps_grid_tables {
            if sem.grid_tables.len() >= 64 {
                sem.grid_tables_truncated = true;
                break;
            }
            sem.grid_tables.push(gt);
        }
        sem.design_notes.extend(ps_notes);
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
    crate::cache_version::check_cancelled()?;
    crate::cad_trace!("inspect.extract", "retain_rows" => opts.retain_rows);
    let _inspection =
        crate::memory_budget::reserve("inspect", doc.entities().count().saturating_mul(512))?;
    let path = Path::new(path_str);
    // XREFs resolve from the scene's host path under the same sandbox policy, so the texts
    // and the document identity derived from the tracked dependencies match the scene.
    let host = scene_ir::scene_host_path(path);
    let policy = fidelity_ext::current_xref_sandbox_policy(&host);
    let mut deps = fidelity_ext::XrefDependencies::default();

    let mut ctx = DocViewContext::new(doc, Some(path));
    ctx.set_tb_aliases(opts.tb_aliases);
    let (raw_layout, br_h, ents, layouts, layout_selection_reason) =
        resolve_active_layout_with_reason(doc, opts.layout_arg, &ctx.layer_states)?;
    let ucs_deg = if opts.auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &ctx.layer_states)
    } else {
        0.0
    };
    ctx.set_rotation(Rotation2D::from_ucs_deg(ucs_deg));

    let mut accum = ExtractionAccum::with_capacity(ents.len(), opts.retain_rows);
    let mut blk_visit_budget: usize = crate::DEFAULT_MAX_EXPANDED_ENTITIES as usize;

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
    let wipeout_xref = apply_wipeout_and_xref_texts(
        &ctx,
        &layout_analysis::WipeoutXrefOpts {
            host: &host,
            raw_layout: &raw_layout,
            auto_rotate: opts.auto_rotate,
            include_occluded: opts.include_occluded,
            policy: &policy,
        },
        &mut deps,
        &mut accum.texts,
    );

    // Deduplicate nearby identical texts & stitch single-char tokens ONLY for internal semantic
    // analyzers. Keep `inspect.texts` strictly physical for lossless parity with `query --type ANY_TEXT`.
    let dedup_texts = dedup_and_stitch_texts_rs(accum.texts.clone());
    let (lossless_texts, stitched_tokens_total) = prepare_lossless_texts_rs(accum.texts);
    accum.texts = Vec::new();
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
        &raw_layout,
        &ents,
        &ctx.layer_states,
        &ctx.blk_bboxes,
        &ctx.xclip_index,
        ctx.rotation.cos_a,
        ctx.rotation.sin_a,
        ctx.rotation.do_rot,
        accum.visible_entities,
        &mut accum.boxes,
        &mut accum.box_is_text,
    );
    let sheet_bbox =
        bbox_details.map(|r| BBoxDict::from_bounds(r.sheet.0, r.sheet.1, r.sheet.2, r.sheet.3));
    let extents_bbox = bbox_details
        .map(|r| BBoxDict::from_bounds(r.extents.0, r.extents.1, r.extents.2, r.extents.3));
    let bbox_outliers_excluded = bbox_details.map(|r| r.outliers_excluded).unwrap_or(0);
    let bbox = sheet_bbox.clone();
    accum.boxes = Vec::new();
    accum.box_is_text = Vec::new();
    bind_dim_targets_rs(
        &mut accum.dims,
        &accum.geom_anchors,
        &dedup_texts,
        bbox.as_ref(),
    );

    let mut sem = analyze_layout_semantics(
        &ctx,
        &LayoutAnalysisInput {
            raw_layout: &raw_layout,
            ents: &ents,
            visible_entities: accum.visible_entities,
            lossless_texts: &lossless_texts,
            dedup_texts: &dedup_texts,
            native_tables: &accum.native_tables,
            bbox: bbox.as_ref(),
        },
    )?;

    // Auto Model retains its historical hybrid output. Explicit Model only advertises
    // paper content in summaries. The "all" caller already inspects each layout.
    let hybrid = opts.layout_arg.is_empty() || opts.layout_arg.eq_ignore_ascii_case("auto");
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
        layouts,
        rich_other_layouts: diag.rich_other_layouts,
        other_layouts: diag.other_layouts,
        entity_types: accum.entity_types,
        layers_counts: accum.layers_counts,
        aci_counts: accum.aci_counts,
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
        stitched_tables: diag.stitched_tables,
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
    if let Some(wanted) = parse_fields_set(fields) {
        if wanted.iter().all(|key| matches!(key.as_str(),
            "bbox" | "sheet_bbox" | "extents_bbox" | "active_layout" | "visible_entities"
            | "texts" | "dims" | "frames" | "entity_rows" | "title_block" | "grid_tables"
            | "design_notes" | "native_tables" | "callout_clusters"))
        {
            let cap = if full { usize::MAX } else { max_texts };
            let mut value = serde_json::json!({
                "ok": true,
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
                obj.retain(|k, _| {
                    k == "ok"
                        || k == "doc_id"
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

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::tables::TextStyle;
    use diagnostics::{
        build_other_layout_hints, collect_missing_shx_fonts, compute_3d_solid_dominance,
        resolve_oda_fallback, Solid3DDominance,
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
        assert_eq!(resolve_oda_fallback(&non_dom, 0, false, 0, 0), (false, None));
        assert_eq!(
            resolve_oda_fallback(&non_dom, 0, false, 0, 3),
            (true, Some("unextracted_proxy_entities(3)".to_string()))
        );
        assert_eq!(
            resolve_oda_fallback(&non_dom, 2, true, 5, 3),
            (true, Some("ole2frame_unrendered(2)".to_string()))
        );

        let dom = Solid3DDominance {
            solid_3d_count: 10,
            denom_3d: 12,
            dominant: true,
            reason: Some("3d_solid_dominant(10/12)".to_string()),
        };
        assert_eq!(
            resolve_oda_fallback(&dom, 2, true, 5, 3),
            (true, Some("3d_solid_dominant(10/12)".to_string()))
        );

        let mut doc = CadDocument::new();
        let mut st = TextStyle::new("S1");
        st.font_file = "fonts/custom_missing_alpha.shx".to_string();
        st.big_font_file = "C:\\cad\\custom_missing_big.shx".to_string();
        let _ = doc.text_styles.add(st);
        let mut ttf = TextStyle::new("S2");
        ttf.font_file = "arial.ttf".to_string();
        let _ = doc.text_styles.add(ttf);

        let ctx = DocViewContext::new(&doc, None);
        let mut refs = HashSet::new();
        refs.insert("s1".to_string());
        refs.insert("s2".to_string());
        let missing = collect_missing_shx_fonts(
            &doc,
            &ctx.decode_ctx.shx_registry,
            &refs,
            &BTreeMap::new(),
        );
        assert_eq!(
            missing,
            vec![
                "custom_missing_alpha.shx".to_string(),
                "custom_missing_big.shx".to_string()
            ]
        );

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
                direct_native_tables: 0,
                block_handle: Handle::NULL,
            },
            LayoutSummary {
                name: "Sheet1".to_string(),
                raw_name: "Sheet1".to_string(),
                entities: 25,
                annotations: 8,
                direct_native_tables: 1,
                block_handle: Handle::NULL,
            },
            LayoutSummary {
                name: "Empty".to_string(),
                raw_name: "Empty".to_string(),
                entities: 0,
                annotations: 0,
                direct_native_tables: 0,
                block_handle: Handle::NULL,
            },
        ];
        let (rich, other) = build_other_layout_hints(&layouts, "Model", &[]);
        assert_eq!(rich.len(), 1);
        assert_eq!(rich[0].name, "Sheet1");
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].name, "Sheet1");
        assert_eq!(other[0].hint, "Re-run with --layout \"Sheet1\"");
    }
}

