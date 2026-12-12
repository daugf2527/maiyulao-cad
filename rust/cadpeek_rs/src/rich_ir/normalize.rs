//! Single lossless `RichSceneIR` frontend normalizer.
//!
//! Replaces the duplicated `CadDocument` entity walkers previously copied across
//! `svg_labels.rs`, `pdf_export.rs`, `render.rs`, and `tiles.rs` with ONE unified
//! traversal that handles:
//! - `SORTENTSTABLE` (`DRAWORDER`)
//! - `XREF` recursive resolution + child table/linetype/text-style/xclip isolation
//! - Nested `XCLIP` + PaperSpace `Viewport` (`VPCLIP` non-rectangular & rectangular + `VPFROZEN`)
//! - `ByBlock` / `ByLayer` color, lineweight, linetype & transparency inheritance
//! - Complex linetypes (`LineTypeComplexData` text & shape steppers)
//! - `LWPOLYLINE` variable-width quads, constant width, bulge arcs & OCS mirroring
//! - `HATCH` solid/gradient fills, clipped vector pattern segments & sub-pixel wash
//! - `ACAD_TABLE` `*T` blocks & `MergedTableLayout` + `FIELD` resolution
//! - `DIMENSION` `*D` blocks & `EntityType::explode()` fallback (skipping hidden constraint layers)
//! - `Solid3D`/`Region`/`Surface`/`Body` ACIS wireframes & `Mesh`/`Polyface`/`3DFace`
//! - `RasterImage` safe `image 0.25` decoding (cached per build) & placeholder fallback
//! - `Wipeout`, `MultiLeader`, `Tolerance`, `Point`, `Ray`, `XLine`, `Extended`/`Unknown` proxy graphics

use super::{
    explode_bridge, linetype, raster_vpclip, ClipRegion, GradientFillMeta, HatchTilingLine,
    ResolvedColor, RichBuildOptions,
    RichFillRule, RichPrimitive, RichSceneIR, SortOrderIndex, StyleEntry, StyleId, StyleTable,
};
use crate::fidelity_ext::{resolve_xrefs_rs, ResolvedXref};
use crate::hatch_table::{
    build_var_width_quads, extract_mtext_inline_aci, fit_table_cell_lines,
    generate_hatch_pattern_segments, MergedTableLayout,
};
use crate::render::{
    append_bulge_arc, build_linetype_tables, build_text_style_font_map, cached_shx_registry,
    effective_text_rot, is_renderable_ps_viewport,
    viewport_model_to_paper_mat, wrap_mtext_lines_with_ctx, Mat2D,
};
use crate::{
    build_layer_states, build_text_style_map, cad_text_has_underline, compute_block_bboxes,
    compute_block_bboxes_with_xclip, compute_smart_bbox_unrounded_rs,
    compute_smart_bbox_with_stats,
    detect_ucs_deg, entity_bbox_rotated_indexed, entity_is_visible,
    expand_insert_boxes_for_smart_bbox, insert_xclip_box_wcs, is_finite_box, ocs_xy,
    parse_mtext_leading_hw, resolve_active_layout, resolve_style_wf_h, resolve_table_cell_text,
    rot_xy, text_anchor_ocs, LayerState, SmartBBoxResult,
};
use acadrust::entities::attribute_definition::{
    HorizontalAlignment as AttHAlign, VerticalAlignment as AttVAlign,
};
use acadrust::entities::hatch::HatchStyleType;
use acadrust::entities::mtext::AttachmentPoint;
use acadrust::entities::text::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::tables::LineType;
use acadrust::{CadDocument, Color, EntityType, Handle, LineWeight};
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ============================================================================
// Shared Layout Preparation & Framing (eliminates 4x duplicate framing passes)
// ============================================================================

/// Precomputed layout metadata, XREFs, draw-order index, and outlier-trimmed bbox
/// shared by `render`, `svg_labels`, `pdf_export`, and `tiles`.
pub struct PreparedLayout<'a> {
    pub raw_layout: String,
    pub decoded_layout: String,
    pub block_record_handle: Handle,
    pub ucs_deg: f64,
    pub layer_states: HashMap<String, LayerState>,
    pub blk_bboxes: HashMap<String, (f64, f64, f64, f64)>,
    pub xclip_index: crate::scene_ir::XClipIndex,
    pub resolved_xrefs: Vec<ResolvedXref>,
    pub sort_index: SortOrderIndex<'a>,
    pub ordered_ents: Vec<&'a EntityType>,
    pub ps_viewports: Vec<&'a acadrust::entities::Viewport>,
    pub visible_entities: usize,
    pub visible_texts: usize,
    pub has_image: bool,
    pub has_underlay: bool,
    /// Unpadded robust smart bounding box `(xmin, ymin, xmax, ymax)` in UCS-rotated space.
    pub smart_bbox: Option<(f64, f64, f64, f64)>,
}

impl<'a> PreparedLayout<'a> {
    /// Prepare the active layout resolved from `layout_arg`.
    pub fn prepare(
        doc: &'a CadDocument,
        path: &Path,
        layout_arg: &str,
        auto_rotate: bool,
        need_bbox: bool,
    ) -> Result<Self, String> {
        let layer_states = build_layer_states(doc);
        let (raw_layout, br_h, ents, _layouts) =
            resolve_active_layout(doc, layout_arg, &layer_states)?;
        Ok(Self::prepare_for_block(
            doc,
            path,
            raw_layout,
            br_h,
            ents,
            layer_states,
            auto_rotate,
            need_bbox,
        ))
    }

    /// Prepare an explicitly chosen layout block (used by multi-layout `pdf --layout all`).
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_for_block(
        doc: &'a CadDocument,
        path: &Path,
        raw_layout: String,
        block_record_handle: Handle,
        ents: Vec<&'a EntityType>,
        layer_states: HashMap<String, LayerState>,
        auto_rotate: bool,
        need_bbox: bool,
    ) -> Self {
        let sort_index = SortOrderIndex::build(doc);
        let ordered_ents = sort_index.ordered_entities(block_record_handle, &ents);
        let ucs_deg = if auto_rotate {
            detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
        } else {
            0.0
        };
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        let (cos_a, sin_a) = (rad.cos(), rad.sin());
        let xclip_index = crate::scene_ir::build_xclip_index(doc);
        let blk_bboxes = compute_block_bboxes_with_xclip(doc, &layer_states, Some(&xclip_index));
        let resolved_xrefs = resolve_xrefs_rs(doc, path, 4);
        let xref_map: HashMap<String, &ResolvedXref> = resolved_xrefs
            .iter()
            .map(|x| (x.block_name.to_ascii_lowercase(), x))
            .collect();

        let mut visible_entities = 0usize;
        let mut visible_texts = 0usize;
        let mut boxes = Vec::new();
        let mut xref_boxes_all = Vec::new();
        let mut ps_viewports: Vec<&'a acadrust::entities::Viewport> = Vec::new();
        let mut has_image = false;
        let mut has_underlay = false;

        for &e in &ordered_ents {
            // In AutoCAD, turning OFF a PaperSpace VIEWPORT's layer hides only the viewport border
            // frame — the ModelSpace contents projected through the viewport MUST still render!
            if let EntityType::Viewport(vpe) = e {
                if is_renderable_ps_viewport(vpe) {
                    ps_viewports.push(vpe);
                }
            }
            if !entity_is_visible(e, &layer_states) {
                continue;
            }
            visible_entities += 1;
            match e {
                EntityType::Text(_) | EntityType::MText(_) => visible_texts += 1,
                EntityType::RasterImage(_) => has_image = true,
                EntityType::Underlay(_) => has_underlay = true,
                _ => {}
            }
            if need_bbox {
                let eb_opt = entity_bbox_rotated_indexed(
                    doc,
                    e,
                    &blk_bboxes,
                    Some(&xclip_index),
                    cos_a,
                    sin_a,
                    do_rot,
                );
                let mut pushed_xref = false;
                if let Some(ins) = cad_kernel::as_insert(e) {
                    let tiny_or_none = eb_opt
                        .map(|b| (b.2 - b.0).abs() < 1e-6 && (b.3 - b.1).abs() < 1e-6)
                        .unwrap_or(true);
                    if tiny_or_none && xref_map.contains_key(&ins.block_name.to_ascii_lowercase()) {
                        let mut xboxes = Vec::new();
                        let mut xstack = Vec::new();
                        collect_xref_insert_boxes(
                            doc,
                            ins,
                            &xref_map,
                            Mat2D::identity(),
                            cos_a,
                            sin_a,
                            do_rot,
                            0,
                            &mut xstack,
                            &mut xboxes,
                        );
                        if !xboxes.is_empty() {
                            boxes.extend(xboxes.iter().copied());
                            xref_boxes_all.extend(xboxes);
                            pushed_xref = true;
                        }
                    }
                }
                if !pushed_xref {
                    if let Some(eb) = eb_opt {
                        boxes.push(eb);
                    }
                }
            }
        }

        let is_ps = !raw_layout.eq_ignore_ascii_case("Model");
        if need_bbox {
            append_ps_viewport_boxes(is_ps, &ps_viewports, &mut boxes);
            if visible_entities <= 4 {
                expand_sparse_inserts_into_boxes(
                    doc,
                    &ordered_ents,
                    &layer_states,
                    &xclip_index,
                    cos_a,
                    sin_a,
                    do_rot,
                    &xref_boxes_all,
                    &mut boxes,
                );
            }
        }

        let smart_bbox = if need_bbox {
            let mut sb_opt = compute_smart_bbox_unrounded_rs(&boxes);
            // PaperSpace viewports ARE the drawing sheet — never let the P10..P90 outlier fence
            // discard a renderable VIEWPORT just because a dense title block has more small boxes.
            if is_ps {
                for vpe in &ps_viewports {
                    sb_opt = Some(union_box_opt(sb_opt, viewport_box_2d(vpe)));
                }
            }
            sb_opt
        } else {
            None
        };
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, Some(path));
        let decoded_layout = decode_ctx.decode_text(&raw_layout, "");

        Self {
            raw_layout,
            decoded_layout,
            block_record_handle,
            ucs_deg,
            layer_states,
            blk_bboxes,
            xclip_index,
            resolved_xrefs,
            sort_index,
            ordered_ents,
            ps_viewports,
            visible_entities,
            visible_texts,
            has_image,
            has_underlay,
            smart_bbox,
        }
    }

    /// Return the framed target bbox matching `render_file_with_options` (2.5% padding or explicit override).
    pub fn framed_bbox(&self, bbox_override: Option<(f64, f64, f64, f64)>) -> (f64, f64, f64, f64) {
        if let Some(b) = bbox_override {
            (b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3))
        } else if let Some((xmin, ymin, xmax, ymax)) = self.smart_bbox {
            let bw = (xmax - xmin).abs();
            let bh = (ymax - ymin).abs();
            let max_dim = bw.max(bh).max(1e-9);
            let px = (bw * 0.025).max(max_dim * 0.005);
            let py = (bh * 0.025).max(max_dim * 0.005);
            (xmin - px, ymin - py, xmax + px, ymax + py)
        } else {
            (0.0, 0.0, 100.0, 100.0)
        }
    }
}

#[inline]
fn viewport_box_2d(vpe: &acadrust::entities::Viewport) -> (f64, f64, f64, f64) {
    let hw = vpe.width * 0.5;
    let hh = vpe.height * 0.5;
    (
        vpe.center.x - hw,
        vpe.center.y - hh,
        vpe.center.x + hw,
        vpe.center.y + hh,
    )
}

#[inline]
fn union_box_opt(
    acc: Option<(f64, f64, f64, f64)>,
    b: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    match acc {
        Some((x0, y0, x1, y1)) => (x0.min(b.0), y0.min(b.1), x1.max(b.2), y1.max(b.3)),
        None => b,
    }
}

fn append_ps_viewport_boxes(
    is_ps: bool,
    ps_viewports: &[&acadrust::entities::Viewport],
    boxes: &mut Vec<(f64, f64, f64, f64)>,
) {
    if is_ps {
        for vpe in ps_viewports {
            boxes.push(viewport_box_2d(vpe));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_sparse_inserts_into_boxes(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    xclip_index: &crate::scene_ir::XClipIndex,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    xref_boxes_all: &[(f64, f64, f64, f64)],
    boxes: &mut Vec<(f64, f64, f64, f64)>,
) {
    let mut expanded = Vec::new();
    for &e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        if let Some(ins) = cad_kernel::as_insert(e) {
            if insert_xclip_box_wcs(doc, Some(xclip_index), ins).is_none() {
                expand_insert_boxes_for_smart_bbox(
                    doc,
                    ins,
                    layer_states,
                    cos_a,
                    sin_a,
                    do_rot,
                    0,
                    &mut expanded,
                );
            }
        }
    }
    if expanded.len() >= 12 {
        *boxes = expanded;
        boxes.extend_from_slice(xref_boxes_all);
    }
}

/// Sample OCS bulge polyline vertices `(x, y, bulge)` into transformed 2D world coordinates.
fn sample_ocs_bulge_world(
    verts: &[(f64, f64, f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    elevation: f64,
    px_scale: f64,
    mat: &Mat2D,
) -> Vec<[f64; 2]> {
    let n = verts.len();
    let segs = if closed { n } else { n - 1 };
    let tilted = normal.x.abs() >= 1e-6 || normal.y.abs() >= 1e-6;
    let mir_bulge = if normal.z < -0.999 { -1.0 } else { 1.0 };
    let mut local_pts: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
    if tilted {
        local_pts.push((verts[0].0, verts[0].1));
        for i in 0..segs {
            let v0 = verts[i];
            let v1 = verts[(i + 1) % n];
            append_bulge_arc(&mut local_pts, (v0.0, v0.1), (v1.0, v1.1), v0.2, px_scale);
        }
        for pt in &mut local_pts {
            *pt = crate::ocs_to_wcs_xy(normal, pt.0, pt.1, elevation);
        }
    } else {
        local_pts.push(ocs_xy(normal.z, verts[0].0, verts[0].1));
        for i in 0..segs {
            let v0 = verts[i];
            let v1 = verts[(i + 1) % n];
            let p0 = ocs_xy(normal.z, v0.0, v0.1);
            let p1 = ocs_xy(normal.z, v1.0, v1.1);
            append_bulge_arc(&mut local_pts, p0, p1, v0.2 * mir_bulge, px_scale);
        }
    }
    local_pts
        .into_iter()
        .map(|(x, y)| {
            let (wx, wy) = mat.apply(x, y);
            [wx, wy]
        })
        .collect()
}

/// Fast smart-bbox finalizer for `inspect_doc_rs` reusing already-collected entity `boxes`
/// without allocating `SortOrderIndex` or duplicating `ordered_ents`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_smart_bbox_details_for_inspect<'a>(
    doc: &'a CadDocument,
    path: &Path,
    raw_layout: &str,
    ents: &[&'a EntityType],
    layer_states: &HashMap<String, LayerState>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_index: &crate::scene_ir::XClipIndex,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    visible_entities: usize,
    boxes: &mut Vec<(f64, f64, f64, f64)>,
) -> Option<SmartBBoxResult> {
    let resolved_xrefs = resolve_xrefs_rs(doc, path, 4);
    let xref_map: HashMap<String, &ResolvedXref> = resolved_xrefs
        .iter()
        .map(|x| (x.block_name.to_ascii_lowercase(), x))
        .collect();
    let is_ps = !raw_layout.eq_ignore_ascii_case("Model");
    let mut ps_viewports: Vec<&'a acadrust::entities::Viewport> = Vec::new();
    let mut xref_boxes_all: Vec<(f64, f64, f64, f64)> = Vec::new();

    if !xref_map.is_empty() || is_ps {
        for &e in ents {
            if is_ps {
                if let EntityType::Viewport(vpe) = e {
                    if is_renderable_ps_viewport(vpe) {
                        ps_viewports.push(vpe);
                    }
                }
            }
            if !entity_is_visible(e, layer_states) {
                continue;
            }
            if let Some(ins) = cad_kernel::as_insert(e) {
                if xref_map.contains_key(&ins.block_name.to_ascii_lowercase()) {
                    let eb_opt = entity_bbox_rotated_indexed(
                        doc,
                        e,
                        blk_bboxes,
                        Some(xclip_index),
                        cos_a,
                        sin_a,
                        do_rot,
                    );
                    let tiny_or_none = eb_opt
                        .map(|b| (b.2 - b.0).abs() < 1e-6 && (b.3 - b.1).abs() < 1e-6)
                        .unwrap_or(true);
                    if tiny_or_none {
                        let mut xboxes = Vec::new();
                        let mut xstack = Vec::new();
                        collect_xref_insert_boxes(
                            doc,
                            ins,
                            &xref_map,
                            Mat2D::identity(),
                            cos_a,
                            sin_a,
                            do_rot,
                            0,
                            &mut xstack,
                            &mut xboxes,
                        );
                        if !xboxes.is_empty() {
                            if let Some(eb) = eb_opt {
                                if let Some(pos) = boxes.iter().position(|&b| {
                                    (b.0 - eb.0).abs() < 1e-9
                                        && (b.1 - eb.1).abs() < 1e-9
                                        && (b.2 - eb.2).abs() < 1e-9
                                        && (b.3 - eb.3).abs() < 1e-9
                                }) {
                                    boxes.swap_remove(pos);
                                }
                            }
                            boxes.extend(xboxes.iter().copied());
                            xref_boxes_all.extend(xboxes);
                        }
                    }
                }
            }
        }
    }
    append_ps_viewport_boxes(is_ps, &ps_viewports, boxes);
    if visible_entities <= 4 {
        expand_sparse_inserts_into_boxes(
            doc,
            ents,
            layer_states,
            xclip_index,
            cos_a,
            sin_a,
            do_rot,
            &xref_boxes_all,
            boxes,
        );
    }

    let mut res_opt = compute_smart_bbox_with_stats(boxes);
    if is_ps {
        for vpe in &ps_viewports {
            let vb = viewport_box_2d(vpe);
            res_opt = Some(match res_opt {
                Some(r) => SmartBBoxResult {
                    sheet: union_box_opt(Some(r.sheet), vb),
                    extents: union_box_opt(Some(r.extents), vb),
                    outliers_excluded: r.outliers_excluded,
                },
                None => SmartBBoxResult {
                    sheet: vb,
                    extents: vb,
                    outliers_excluded: 0,
                },
            });
        }
    }
    res_opt
}

#[allow(clippy::too_many_arguments)]
fn collect_xref_insert_boxes(
    parent_doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    xref_map: &HashMap<String, &ResolvedXref>,
    parent_mat: Mat2D,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    depth: usize,
    stack: &mut Vec<String>,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    if crate::check_block_expand(depth, &ins.block_name, stack) != crate::BlockExpandGuard::Allow {
        return;
    }
    let Some(xref) = xref_map.get(&ins.block_name.to_ascii_lowercase()).copied() else {
        return;
    };
    let base_pt = cad_kernel::block_base_point(parent_doc, &ins.block_name);

    let child_xref_map: HashMap<String, &ResolvedXref> = xref
        .children
        .iter()
        .map(|c| (c.block_name.to_ascii_lowercase(), c))
        .collect();
    let xref_blk_bboxes = compute_block_bboxes(&xref.doc, &xref.layer_states);
    let xref_xclip = crate::scene_ir::build_xclip_index(&xref.doc);
    let xclip_box = if depth == 0 {
        insert_xclip_box_wcs(parent_doc, None, ins)
    } else {
        None
    };
    let msp_ents: Vec<&EntityType> = xref
        .doc
        .block_records
        .get("*Model_Space")
        .map(|br| {
            br.entity_handles
                .iter()
                .filter_map(|h| xref.doc.get_entity(*h))
                .collect()
        })
        .unwrap_or_default();

    stack.push(ins.block_name.clone());
    let insbase = xref.doc.header.model_space_insertion_base;
    let (corner_cells, _) = cad_kernel::expand_insert_corner_cells_se3(
        ins,
        base_pt,
        Some(insbase),
        cad_kernel::MAX_MINSERT_DIM,
    );
    for cell in corner_cells {
        let ca = cell.mat2d();
        let eff_mat = parent_mat.mul(&Mat2D {
            a: ca[0],
            b: ca[1],
            c: ca[2],
            d: ca[3],
            tx: ca[4],
            ty: ca[5],
        });

        for &xe in &msp_ents {
            if !entity_is_visible(xe, &xref.layer_states) {
                continue;
            }
            if let Some(sub_ins) = cad_kernel::as_insert(xe) {
                if child_xref_map.contains_key(&sub_ins.block_name.to_ascii_lowercase()) {
                    let mut sub_out = Vec::new();
                    collect_xref_insert_boxes(
                        &xref.doc,
                        sub_ins,
                        &child_xref_map,
                        eff_mat,
                        cos_a,
                        sin_a,
                        do_rot,
                        depth + 1,
                        stack,
                        &mut sub_out,
                    );
                    if !sub_out.is_empty() {
                        out.extend(sub_out);
                        continue;
                    }
                }
            }
            if let Some((bx0, by0, bx1, by1)) = entity_bbox_rotated_indexed(
                &xref.doc,
                xe,
                &xref_blk_bboxes,
                Some(&xref_xclip),
                1.0,
                0.0,
                false,
            ) {
                let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                let mut xmin = f64::INFINITY;
                let mut ymin = f64::INFINITY;
                let mut xmax = f64::NEG_INFINITY;
                let mut ymax = f64::NEG_INFINITY;
                for (cx, cy) in corners {
                    let (wx, wy) = eff_mat.apply(cx, cy);
                    let (rx, ry) = if do_rot {
                        rot_xy(wx, wy, cos_a, sin_a)
                    } else {
                        (wx, wy)
                    };
                    xmin = xmin.min(rx);
                    ymin = ymin.min(ry);
                    xmax = xmax.max(rx);
                    ymax = ymax.max(ry);
                }
                if is_finite_box((xmin, ymin, xmax, ymax)) {
                    let mut wb = (xmin, ymin, xmax, ymax);
                    if let Some((cx0, cy0, cx1, cy1)) = xclip_box {
                        let cpts = [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)];
                        let mut cxmin = f64::INFINITY;
                        let mut cymin = f64::INFINITY;
                        let mut cxmax = f64::NEG_INFINITY;
                        let mut cymax = f64::NEG_INFINITY;
                        for (px, py) in cpts {
                            let (rx, ry) = if do_rot {
                                rot_xy(px, py, cos_a, sin_a)
                            } else {
                                (px, py)
                            };
                            cxmin = cxmin.min(rx);
                            cymin = cymin.min(ry);
                            cxmax = cxmax.max(rx);
                            cymax = cymax.max(ry);
                        }
                        let ix0 = wb.0.max(cxmin);
                        let iy0 = wb.1.max(cymin);
                        let ix1 = wb.2.min(cxmax);
                        let iy1 = wb.3.min(cymax);
                        if ix1 < ix0 || iy1 < iy0 {
                            continue;
                        }
                        wb = (ix0, iy0, ix1, iy1);
                    }
                    out.push(wb);
                }
            }
        }
    }
    stack.pop();
}

// ============================================================================
// Helper Filters
// ============================================================================

pub(crate) fn should_skip_proxy_stub_text(
    trimmed: &str,
    is_placeholder: bool,
    has_polylines: bool,
) -> bool {
    !is_placeholder
        && has_polylines
        && (trimmed.contains("(Aec") || trimmed.contains("Proxy") || trimmed.contains("AcDb"))
}

pub(crate) fn cap_proxy_text_height(th: f64, scale_est: f64, bbox_h: Option<f64>) -> f64 {
    let max_h = match bbox_h {
        Some(bh) if bh.is_finite() => (bh * 0.25).max(0.5),
        _ => f64::INFINITY,
    };
    (th.abs().max(0.5) * scale_est).min(max_h)
}

fn resolve_entity_color(
    color: Color,
    eff_layer_lower: &str,
    layer_states: &HashMap<String, LayerState>,
    parent_color: ResolvedColor,
) -> ResolvedColor {
    match color {
        Color::ByBlock => parent_color,
        Color::Index(0) => parent_color,
        Color::ByLayer | Color::None => {
            if let Some(ls) = layer_states.get(eff_layer_lower) {
                if let Some((r, g, b)) = ls.true_color {
                    return ResolvedColor::Rgb([r, g, b]);
                }
                ResolvedColor::Aci(ls.aci.clamp(1, 255) as u8)
            } else {
                ResolvedColor::Aci(7)
            }
        }
        Color::Index(idx) => ResolvedColor::Aci(idx),
        Color::Rgb { r, g, b } => ResolvedColor::Rgb([r, g, b]),
    }
}

fn resolve_entity_alpha(
    t: acadrust::types::Transparency,
    eff_layer_lower: &str,
    layer_states: &HashMap<String, LayerState>,
    parent_alpha: u8,
) -> u8 {
    match t {
        acadrust::types::Transparency::Explicit(val) => 255u8.saturating_sub(val).max(16),
        acadrust::types::Transparency::ByBlock => parent_alpha,
        acadrust::types::Transparency::ByLayer => layer_states
            .get(eff_layer_lower)
            .map(|ls| ls.transparency_alpha)
            .unwrap_or(255),
    }
}

fn resolve_lineweight_mm_x100(
    lw: LineWeight,
    eff_layer_lower: &str,
    layer_states: &HashMap<String, LayerState>,
) -> Option<u16> {
    let mm = match lw {
        LineWeight::ByLayer => layer_states
            .get(eff_layer_lower)
            .and_then(|ls| ls.lineweight_mm),
        LineWeight::Value(_) => lw.millimeters(),
        _ => None,
    };
    mm.filter(|&v| v.is_finite() && v > 0.0)
        .map(|v| (v * 100.0).round().clamp(1.0, 2110.0) as u16)
}

// ============================================================================
// Core Normalizer Context
// ============================================================================

struct RichBuildCtx<'a> {
    doc: &'a CadDocument,
    decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    parent_path: &'a Path,
    layer_states: &'a HashMap<String, LayerState>,
    sort_index: SortOrderIndex<'a>,
    text_styles: HashMap<String, (f64, f64)>,
    text_style_fonts: HashMap<String, (String, String)>,
    xref_map: HashMap<String, &'a ResolvedXref>,
    xclip_index: crate::scene_ir::XClipIndex,
    anno_active_scale_name: String,
    lt_by_handle: HashMap<Handle, String>,
    complex_linetypes: HashMap<String, &'a LineType>,
    merged_linetypes: HashMap<String, Vec<f64>>,
    shx_reg: Option<Arc<crate::shx_font::ShxFontRegistry>>,
    global_lt_scale: f64,
    /// Extra linetype scale multiplier for PaperSpace viewports when `PSLTSCALE == 0`
    /// (`1.0` in ModelSpace and when `PSLTSCALE == 1`). Block `INSERT` scaling never
    /// scales linetype dash lengths in AutoCAD.
    vp_lt_scale: f64,
    vp_frozen_layers: HashSet<String>,
    /// Per-viewport layer property overrides (`ADSK_XREC_LAYER_{COLOR,ALPHA,LINEWT,LINETYPE}_OVR`),
    /// populated while traversing a PaperSpace viewport and cleared afterward.
    vp_layer_overrides: HashMap<String, LayerState>,
    parent_alpha: u8,
    layer_filter: Option<HashSet<String>>,
    raster_cache: HashMap<PathBuf, Option<Arc<raster_vpclip::DecodedRasterImage>>>,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,

    // Build configuration
    px_per_unit: f64,
    view_span_world: f64,
    subpixel_cull: bool,
    mega_guard: bool,
    text_only: bool,
    expand_complex_linetypes: bool,
    generate_hatch_patterns: bool,
    decode_rasters: bool,

    // Accumulated IR outputs
    styles: StyleTable,
    clips: Vec<ClipRegion>,
    primitives: Vec<RichPrimitive>,
    next_label_group: u32,
    viewport_rendered: bool,
    unsupported_count: usize,
    unsupported_kinds: Vec<&'static str>,
    complex_linetype_texts: usize,
    exploded_fallbacks: usize,
    raster_quads: usize,
    nonrect_vpclips: usize,
    depth_truncated_count: usize,
    /// Cumulative non-solid HATCH pattern segments emitted across the entire sheet (OOM cap).
    hatch_segments_total: usize,
    /// Cumulative decoded raster RGBA bytes cached in `raster_cache` (OOM cap).
    raster_decoded_bytes: usize,
}

impl<'a> RichBuildCtx<'a> {
    fn note_unsupported(&mut self, kind: &'static str) {
        self.unsupported_count += 1;
        if !self.unsupported_kinds.contains(&kind) {
            self.unsupported_kinds.push(kind);
        }
    }

    fn style_font_pair(&self, style: &str) -> (String, String) {
        self.text_style_fonts
            .get(&style.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }

    fn style_font_name(&self, style: &str) -> &str {
        self.text_style_fonts
            .get(&style.to_ascii_lowercase())
            .map(|(p, b)| if !p.is_empty() { p.as_str() } else { b.as_str() })
            .unwrap_or("")
    }

    fn resolve_entity_linetype_name(&self, e: &EntityType, eff_layer_lower: &str, parent_lt: &str) -> String {
        let c = e.common();
        let raw = if !c.linetype.is_empty() {
            c.linetype.to_ascii_lowercase()
        } else if let Some(h) = c.linetype_handle {
            self.lt_by_handle.get(&h).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        if raw == "byblock" {
            return parent_lt.to_string();
        }
        if raw.is_empty() || raw == "bylayer" {
            return self
                .vp_layer_overrides
                .get(eff_layer_lower)
                .or_else(|| self.layer_states.get(eff_layer_lower))
                .map(|ls| ls.linetype.to_ascii_lowercase())
                .unwrap_or_else(|| "continuous".to_string());
        }
        raw
    }

    fn intern_fixed_style(&mut self, layer: &str, rgb: [u8; 3]) -> StyleId {
        self.styles.intern(StyleEntry {
            layer_name: layer.to_string(),
            color: ResolvedColor::FixedRgb(rgb),
            alpha: 255,
            lineweight_mm_x100: None,
            linetype_name: "continuous".to_string(),
            linetype_scale_x1000: 1000,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_polyline_with_linetype(
        &mut self,
        pts: Vec<[f64; 2]>,
        closed: bool,
        style_id: StyleId,
        lt_name: &str,
        ent_ltscale: f64,
        width_mul: f32,
        constant_width_world: f64,
        clip_id: Option<u32>,
    ) {
        if pts.len() < 2 {
            return;
        }
        if self.expand_complex_linetypes {
            let key = lt_name.to_ascii_lowercase();
            if let Some(&lt) = self.complex_linetypes.get(&key) {
                if linetype::is_complex_linetype(lt) {
                    let eff_scale = (ent_ltscale.abs().max(1e-6) * self.global_lt_scale * self.vp_lt_scale).clamp(1e-4, 1e6);
                    let expanded = linetype::expand_complex_linetype(
                        &pts,
                        closed,
                        lt,
                        eff_scale,
                        self.shx_reg.as_deref(),
                    );
                    let mut segs: Vec<([f64; 2], [f64; 2])> = Vec::with_capacity(
                        expanded.dashes.len() + expanded.shape_strokes.len(),
                    );
                    for seg in expanded.dashes {
                        for w in seg.windows(2) {
                            segs.push((w[0], w[1]));
                        }
                    }
                    for sh in expanded.shape_strokes {
                        for w in sh.windows(2) {
                            segs.push((w[0], w[1]));
                        }
                    }
                    if !segs.is_empty() {
                        self.primitives.push(RichPrimitive::StrokeSegments(Box::new(crate::rich_ir::StrokeSegmentsData {
                            segments: segs,
                            style: style_id,
                            width_mul,
                            force_solid: true,
                            hatch_clip_loops: None,
                            hatch_tiling: None,
                            clip_id,
                        })));
                    }
                    for txt in expanded.texts {
                        self.complex_linetype_texts += 1;
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: txt.text,
                            anchor_world: txt.anchor,
                            height_world: txt.height,
                            width_factor: 0.85,
                            rotation_rad: txt.rotation_rad,
                            align_x: 0.5,
                            align_y: 0.5,
                            underlined: false,
                            primary_font: String::new(),
                            big_font: String::new(),
                            etype: "LINETYPE",
                            handle: None,
                            is_label: false,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: style_id,
                            clip_id,
                        })));
                    }
                    return;
                }
            }
        }
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts,
            closed,
            style: style_id,
            width_mul,
            constant_width_world,
            force_solid: false,
            explicit_dash_px: None,
            clip_id,
        });
    }

    fn emit_raster_image_or_placeholder(
        &mut self,
        img: &acadrust::entities::RasterImage,
        mat: Mat2D,
        alpha_u8: u8,
        eff_layer: &str,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) {
        if self.decode_rasters {
            const MAX_TOTAL_RASTER_DECODED_BYTES: usize = 384 * 1024 * 1024;
            let m6 = [mat.a, mat.b, mat.c, mat.d, mat.tx, mat.ty];
            if let Some(spec) =
                raster_vpclip::build_raster_quad_spec(self.doc, img, self.parent_path, m6, alpha_u8)
            {
                let decoded_opt = if let Some(cached) = self.raster_cache.get(&spec.resolved_path) {
                    cached.clone()
                } else if self.raster_decoded_bytes >= MAX_TOTAL_RASTER_DECODED_BYTES {
                    self.raster_cache.insert(spec.resolved_path.clone(), None);
                    None
                } else {
                    let loaded = raster_vpclip::decode_raster_image_safe(&spec.resolved_path)
                        .ok()
                        .map(Arc::new);
                    if let Some(ref d) = loaded {
                        let bytes = d
                            .rgba_premul
                            .len()
                            .saturating_add(d.raw_jpeg.as_ref().map_or(0, |b| b.len()));
                        self.raster_decoded_bytes = self.raster_decoded_bytes.saturating_add(bytes);
                    }
                    self.raster_cache
                        .insert(spec.resolved_path.clone(), loaded.clone());
                    loaded
                };
                if let Some(decoded) = decoded_opt {
                    self.raster_quads += 1;
                    self.primitives.push(RichPrimitive::RasterQuad(Box::new(crate::rich_ir::RasterQuadData {
                        spec,
                        decoded,
                        style: style_id,
                        clip_id,
                    })));
                    return;
                }
            }
        }

        self.note_unsupported("IMAGE");
        let w_px = img.size.x;
        let h_px = img.size.y;
        if !(w_px.is_finite() && h_px.is_finite() && w_px > 0.0 && h_px > 0.0) {
            return;
        }
        let ux = img.u_vector.x * w_px;
        let uy = img.u_vector.y * w_px;
        let vx = img.v_vector.x * h_px;
        let vy = img.v_vector.y * h_px;
        let p0 = mat.apply(img.insertion_point.x, img.insertion_point.y);
        let p1 = mat.apply(img.insertion_point.x + ux, img.insertion_point.y + uy);
        let p2 = mat.apply(
            img.insertion_point.x + ux + vx,
            img.insertion_point.y + uy + vy,
        );
        let p3 = mat.apply(img.insertion_point.x + vx, img.insertion_point.y + vy);

        let border_style = self.intern_fixed_style(eff_layer, [138, 152, 172]);
        let cross_style = self.intern_fixed_style(eff_layer, [206, 214, 224]);
        let label_style = self.intern_fixed_style(eff_layer, [110, 125, 145]);

        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: vec![[p0.0, p0.1], [p1.0, p1.1], [p2.0, p2.1], [p3.0, p3.1]],
            closed: true,
            style: border_style,
            width_mul: 1.0,
            constant_width_world: 0.0,
            force_solid: false,
            explicit_dash_px: Some([6.0, 4.0]),
            clip_id,
        });
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: vec![[p0.0, p0.1], [p2.0, p2.1]],
            closed: false,
            style: cross_style,
            width_mul: 0.7,
            constant_width_world: 0.0,
            force_solid: true,
            explicit_dash_px: None,
            clip_id,
        });
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: vec![[p1.0, p1.1], [p3.0, p3.1]],
            closed: false,
            style: cross_style,
            width_mul: 0.7,
            constant_width_world: 0.0,
            force_solid: true,
            explicit_dash_px: None,
            clip_id,
        });

        let sw = ((p1.0 - p0.0).hypot(p1.1 - p0.1) * self.px_per_unit) as f32;
        let sh = ((p3.0 - p0.0).hypot(p3.1 - p0.1) * self.px_per_unit) as f32;
        if sw >= 44.0 && sh >= 22.0 {
            let mut fname = img.file_path.trim().to_string();
            if fname.is_empty() {
                if let Some(dh) = img.definition_handle {
                    if let Some(acadrust::objects::ObjectType::ImageDefinition(def)) =
                        self.doc.objects.get(&dh)
                    {
                        fname = def.file_name.trim().to_string();
                    }
                }
            }
            let base = fname
                .rsplit(['/', '\\'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("IMAGE");
            let label = format!("[IMAGE: {}]", base);
            let cx = 0.25 * (p0.0 + p1.0 + p2.0 + p3.0);
            let cy = 0.25 * (p0.1 + p1.1 + p2.1 + p3.1);
            let target_px = (sw / (label.chars().count().max(6) as f32 * 0.72))
                .clamp(8.0, 14.0)
                .min(sh * 0.35);
            let h_world = (target_px as f64) / (self.px_per_unit.max(1e-9) * 1.28);
            self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                text: label,
                anchor_world: [cx, cy],
                height_world: h_world,
                width_factor: 0.85,
                rotation_rad: 0.0,
                align_x: 0.5,
                align_y: 0.5,
                underlined: false,
                primary_font: String::new(),
                big_font: String::new(),
                etype: "PLACEHOLDER",
                handle: None,
                is_label: false,
                label_group: None,
                group_full_text: None,
                group_anchor_world: None,
                style: label_style,
                clip_id,
            })));
        }
    }

    fn emit_ole2frame_fallback(
        &mut self,
        ole: &acadrust::entities::Ole2Frame,
        mat: Mat2D,
        eff_layer: &str,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) -> bool {
        use acadrust::Entity;
        let bb = ole.bounding_box();
        let (x0, y0, x1, y1) = (bb.min.x, bb.min.y, bb.max.x, bb.max.y);
        let w = (x1 - x0).abs();
        let h = (y1 - y0).abs();
        if !(x0.is_finite()
            && y0.is_finite()
            && x1.is_finite()
            && y1.is_finite()
            && w > 1e-6
            && h > 1e-6)
        {
            return false;
        }
        let mat_scale = mat.scale_est();

        // 1. Prefer native bitmap (PBrush BMP/PNG) or AutoCAD-cropped EMF/WMF (`OlePres000`) visual
        if let Some(vis) = crate::advanced_tables::extract_ole_visual_fallback(ole) {
            match vis {
                crate::advanced_tables::OleVisualPayload::Raster(dec) => {
                    if self.decode_rasters {
                        let px_w = dec.width.max(1) as f64;
                        let px_h = dec.height.max(1) as f64;
                        let p0 = mat.apply(x0, y0);
                        let p_r = mat.apply(x1, y0);
                        let p_t = mat.apply(x0, y1);
                        let spec = super::raster_vpclip::RasterQuadSpec {
                            resolved_path: dec.source_path.clone(),
                            origin: [p0.0, p0.1],
                            u_vec: [(p_r.0 - p0.0) / px_w, (p_r.1 - p0.1) / px_w],
                            v_vec: [(p_t.0 - p0.0) / px_h, (p_t.1 - p0.1) / px_h],
                            pixel_size: [dec.width, dec.height],
                            clip_polygon: None,
                            clip_inverted: false,
                            alpha: 255,
                        };
                        self.raster_quads += 1;
                        self.primitives.push(RichPrimitive::RasterQuad(Box::new(crate::rich_ir::RasterQuadData {
                            spec,
                            decoded: Arc::new(dec),
                            style: style_id,
                            clip_id,
                        })));
                        return true;
                    }
                    // When raster decoding is disabled (e.g. geometry-only IR), outline OLE frame
                    let p0 = mat.apply(x0, y0);
                    let p1 = mat.apply(x1, y0);
                    let p2 = mat.apply(x1, y1);
                    let p3 = mat.apply(x0, y1);
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: vec![[p0.0, p0.1], [p1.0, p1.1], [p2.0, p2.1], [p3.0, p3.1]],
                        closed: true,
                        style: style_id,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: true,
                        explicit_dash_px: None,
                        clip_id,
                    });
                    return true;
                }
                crate::advanced_tables::OleVisualPayload::Vector(vec_cmds) => {
                    let [sx0, sy0, sx1, sy1] = vec_cmds.src_bbox;
                    let sw = (sx1 - sx0).abs().max(1e-6);
                    let sh = (sy1 - sy0).abs().max(1e-6);
                    let map_pt = |[px, py]: [f64; 2]| -> [f64; 2] {
                        let u = (px - sx0) / sw;
                        let v = (py - sy0) / sh;
                        let (wx, wy) = mat.apply(x0 + u * w, y0 + v * h);
                        [wx, wy]
                    };
                    if !self.text_only {
                        let mut style_cache: HashMap<[u8; 3], StyleId> = HashMap::new();
                        for (pts, closed, rgb) in &vec_cmds.polylines {
                            if pts.len() < 2 {
                                continue;
                            }
                            let sid = *style_cache
                                .entry(*rgb)
                                .or_insert_with(|| self.intern_fixed_style(eff_layer, *rgb));
                            let wpts: Vec<[f64; 2]> = pts.iter().map(|&p| map_pt(p)).collect();
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: wpts,
                                closed: *closed,
                                style: sid,
                                width_mul: 0.8,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                clip_id,
                            });
                        }
                    }
                    let mut text_style_cache: HashMap<[u8; 3], StyleId> = HashMap::new();
                    for (txt, anchor, src_h, rgb) in &vec_cmds.texts {
                        let tclean = txt.trim();
                        if tclean.is_empty() {
                            continue;
                        }
                        let sid = *text_style_cache
                            .entry(*rgb)
                            .or_insert_with(|| self.intern_fixed_style(eff_layer, *rgb));
                        let wp = map_pt(*anchor);
                        let h_world = ((src_h.abs() / sh) * h * mat_scale)
                            .clamp(h * 0.008 * mat_scale, h * 0.22 * mat_scale);
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: tclean.to_string(),
                            anchor_world: wp,
                            height_world: h_world,
                            width_factor: 0.80,
                            rotation_rad: 0.0,
                            align_x: 0.0,
                            align_y: 0.90,
                            underlined: false,
                            primary_font: String::new(),
                            big_font: String::new(),
                            etype: "OLE2META",
                            handle: None,
                            is_label: true,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: sid,
                            clip_id,
                        })));
                    }
                    return true;
                }
            }
        }

        // 2. Fallback to structured spreadsheet / Word table grid (with merged-cell span layout)
        let Some((grid, merges)) =
            crate::advanced_tables::extract_primary_ole_grid_with_merges_with_ctx(
                ole,
                &self.decode_ctx,
            )
        else {
            return false;
        };
        let n_rows = grid.len();
        let n_cols = grid.iter().map(|r| r.len()).max().unwrap_or(0);
        if n_rows == 0 || n_cols == 0 {
            return false;
        }

        let mut merge_owner: HashMap<(usize, usize), [usize; 4]> = HashMap::new();
        for &m in &merges {
            for rr in m[0]..=m[2].min(n_rows.saturating_sub(1)) {
                for cc in m[1]..=m[3].min(n_cols.saturating_sub(1)) {
                    merge_owner.insert((rr, cc), m);
                }
            }
        }

        // Compute proportional column widths based on max visual character width per single-col cell
        let mut col_weights = vec![2.5f64; n_cols];
        for (r, row) in grid.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                if let Some(m) = merge_owner.get(&(r, c)) {
                    if m[3] > m[1] {
                        continue;
                    }
                }
                let max_line_units = cell
                    .split('\n')
                    .map(|ln| {
                        ln.trim()
                            .chars()
                            .map(|ch| if ch.is_ascii() { 0.60 } else { 1.05 })
                            .sum::<f64>()
                    })
                    .fold(0.0f64, f64::max);
                col_weights[c] = col_weights[c].max(max_line_units.clamp(2.5, 24.0));
            }
        }
        let weight_sum: f64 = col_weights.iter().sum::<f64>().max(1.0);
        let mut col_x = Vec::with_capacity(n_cols + 1);
        let mut acc = 0.0f64;
        col_x.push(x0);
        for &cw in &col_weights {
            acc += cw / weight_sum;
            col_x.push(x0 + w * acc);
        }
        if let Some(last) = col_x.last_mut() {
            *last = x1;
        }

        let row_h = h / (n_rows as f64);
        let border_style = self.intern_fixed_style(eff_layer, [40, 48, 60]);
        let grid_style = self.intern_fixed_style(eff_layer, [110, 120, 134]);

        // 2a. Outer frame & per-segment grid dividers respecting merged spans
        if !self.text_only {
            let p0 = mat.apply(x0, y0);
            let p1 = mat.apply(x1, y0);
            let p2 = mat.apply(x1, y1);
            let p3 = mat.apply(x0, y1);
            self.primitives.push(RichPrimitive::StrokePolyline {
                pts: vec![[p0.0, p0.1], [p1.0, p1.1], [p2.0, p2.1], [p3.0, p3.1]],
                closed: true,
                style: border_style,
                width_mul: 1.05,
                constant_width_world: 0.0,
                force_solid: true,
                explicit_dash_px: None,
                clip_id,
            });

            let mut segs: Vec<([f64; 2], [f64; 2])> = Vec::with_capacity(n_rows * 2 + n_cols * 2);
            for r in 1..n_rows {
                let ry = y1 - (r as f64) * row_h;
                for c in 0..n_cols {
                    let suppressed = merge_owner
                        .get(&(r - 1, c))
                        .zip(merge_owner.get(&(r, c)))
                        .is_some_and(|(a, b)| a == b);
                    if !suppressed {
                        let a = mat.apply(col_x[c], ry);
                        let b = mat.apply(col_x[c + 1], ry);
                        segs.push(([a.0, a.1], [b.0, b.1]));
                    }
                }
            }
            for c in 1..n_cols {
                let cx = col_x[c];
                for r in 0..n_rows {
                    let suppressed = merge_owner
                        .get(&(r, c - 1))
                        .zip(merge_owner.get(&(r, c)))
                        .is_some_and(|(a, b)| a == b);
                    if !suppressed {
                        let ry0 = y1 - ((r + 1) as f64) * row_h;
                        let ry1 = y1 - (r as f64) * row_h;
                        let a = mat.apply(cx, ry0);
                        let b = mat.apply(cx, ry1);
                        segs.push(([a.0, a.1], [b.0, b.1]));
                    }
                }
            }
            if !segs.is_empty() {
                self.primitives.push(RichPrimitive::StrokeSegments(Box::new(crate::rich_ir::StrokeSegmentsData {
                    segments: segs,
                    style: grid_style,
                    width_mul: 0.65,
                    force_solid: true,
                    hatch_clip_loops: None,
                    hatch_tiling: None,
                    clip_id,
                })));
            }
        }

        // 2b. Cell texts (centered inside single or merged cell span)
        for (r, row) in grid.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let txt = cell.split_whitespace().collect::<Vec<_>>().join(" ");
                if txt.is_empty() {
                    continue;
                }
                let (r0, c0, r1, c1) = match merge_owner.get(&(r, c)) {
                    Some(&[mr0, mc0, mr1, mc1]) => {
                        if r != mr0 || c != mc0 {
                            continue;
                        }
                        (
                            mr0,
                            mc0,
                            mr1.min(n_rows.saturating_sub(1)),
                            mc1.min(n_cols.saturating_sub(1)),
                        )
                    }
                    None => (r, c, r, c),
                };
                let span_rows = (r1 - r0 + 1) as f64;
                let cell_w = (col_x[c1 + 1] - col_x[c0]).max(1e-6);
                let cell_h = row_h * span_rows;
                let cx = 0.5 * (col_x[c0] + col_x[c1 + 1]);
                let cy = y1 - (r0 as f64 + 0.5 * span_rows) * row_h;
                let vis_units: f64 = txt
                    .chars()
                    .map(|ch| if ch.is_ascii() { 0.58 } else { 1.00 })
                    .sum::<f64>()
                    .max(0.8);
                let h_by_row = cell_h.min(row_h * 1.8) * 0.56;
                let h_by_col = (cell_w * 0.88) / (vis_units * 0.78);
                let eff_h = h_by_row.min(h_by_col).max(row_h * 0.22);
                let (wx, wy) = mat.apply(cx, cy);
                self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                    text: txt,
                    anchor_world: [wx, wy],
                    height_world: eff_h * mat_scale,
                    width_factor: 0.78,
                    rotation_rad: 0.0,
                    align_x: 0.5,
                    align_y: 0.5,
                    underlined: false,
                    primary_font: String::new(),
                    big_font: String::new(),
                    etype: "OLE2TABLE",
                    handle: None,
                    is_label: true,
                    label_group: None,
                    group_full_text: None,
                    group_anchor_world: None,
                    style: style_id,
                    clip_id,
                })));
            }
        }
        true
    }

    fn emit_tarch_dxf_fallback(
        &mut self,
        e: &EntityType,
        mat: &Mat2D,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) -> bool {
        use crate::protocol::{decode_single_tarch_dxf_entity, TarchEntityKind};
        let Some(dec) = decode_single_tarch_dxf_entity(e) else {
            return false;
        };
        let mut emitted = false;
        let mut push_poly = |pts: Vec<[f64; 2]>, closed: bool, width_mul: f32| {
            let wpts: Vec<[f64; 2]> = pts
                .into_iter()
                .map(|p| {
                    let (wx, wy) = mat.apply(p[0], p[1]);
                    [wx, wy]
                })
                .collect();
            self.primitives.push(RichPrimitive::StrokePolyline {
                pts: wpts,
                closed,
                style: style_id,
                width_mul,
                constant_width_world: 0.0,
                force_solid: false,
                explicit_dash_px: None,
                clip_id,
            });
            emitted = true;
        };

        match dec.kind {
            TarchEntityKind::Wall => {
                if let (Some(a), Some(b)) = (dec.start, dec.end) {
                    let dx = b[0] - a[0];
                    let dy = b[1] - a[1];
                    let len = dx.hypot(dy);
                    if len > 1e-6 {
                        let half_t = dec.thickness.unwrap_or(200.0).max(1.0) * 0.5;
                        let nx = -dy / len * half_t;
                        let ny = dx / len * half_t;
                        push_poly(
                            vec![
                                [a[0] + nx, a[1] + ny],
                                [b[0] + nx, b[1] + ny],
                                [b[0] - nx, b[1] - ny],
                                [a[0] - nx, a[1] - ny],
                            ],
                            true,
                            1.0,
                        );
                    }
                }
            }
            TarchEntityKind::Axis => {
                if let (Some(a), Some(b)) = (dec.start, dec.end) {
                    push_poly(vec![a, b], false, 0.75);
                }
            }
            TarchEntityKind::Column => {
                if let Some(c) = dec.center {
                    let hw = dec.width.unwrap_or(400.0).max(1.0) * 0.5;
                    let hh = dec.height.unwrap_or(hw * 2.0).max(1.0) * 0.5;
                    let rad = dec.rotation_deg.unwrap_or(0.0).to_radians();
                    let (cr, sr) = (rad.cos(), rad.sin());
                    let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)]
                        .into_iter()
                        .map(|(lx, ly)| [c[0] + lx * cr - ly * sr, c[1] + lx * sr + ly * cr])
                        .collect();
                    push_poly(corners, true, 1.0);
                }
            }
            TarchEntityKind::Opening => {
                if let Some(c) = dec.center {
                    let hw = dec.width.unwrap_or(900.0).max(1.0) * 0.5;
                    let rad = dec.rotation_deg.unwrap_or(0.0).to_radians();
                    let (cr, sr) = (rad.cos(), rad.sin());
                    push_poly(
                        vec![
                            [c[0] - hw * cr, c[1] - hw * sr],
                            [c[0] + hw * cr, c[1] + hw * sr],
                        ],
                        false,
                        1.0,
                    );
                }
            }
            TarchEntityKind::Elevation => {
                if let Some(c) = dec.center {
                    let sz = dec.height.unwrap_or(300.0).max(1.0);
                    push_poly(
                        vec![
                            c,
                            [c[0] - sz * 0.6, c[1] + sz],
                            [c[0] + sz * 0.6, c[1] + sz],
                        ],
                        true,
                        0.9,
                    );
                }
            }
            TarchEntityKind::Other => {}
        }
        emitted
    }

    fn emit_proxy_fallback(
        &mut self,
        e: &EntityType,
        mat: Mat2D,
        eff_layer: &str,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) -> bool {
        let Some(pf) = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &self.decode_ctx) else {
            return false;
        };
        if !pf.polylines.is_empty() || !pf.texts.is_empty() {
            if !self.text_only {
                for poly in &pf.polylines {
                    if poly.len() >= 2 {
                        let wpts: Vec<[f64; 2]> = poly
                            .iter()
                            .map(|&(x, y)| {
                                let (wx, wy) = mat.apply(x, y);
                                [wx, wy]
                            })
                            .collect();
                        self.primitives.push(RichPrimitive::StrokePolyline {
                            pts: wpts,
                            closed: false,
                            style: style_id,
                            width_mul: 1.0,
                            constant_width_world: 0.0,
                            force_solid: false,
                            explicit_dash_px: None,
                            clip_id,
                        });
                    }
                }
            }
            let bbox_h = pf
                .bounds
                .map(|((_, y0), (_, y1))| (y1 - y0).abs() * mat.scale_est());
            let has_polylines = !pf.polylines.is_empty();
            for (tx, ty, th, txt) in &pf.texts {
                let trimmed = txt.trim();
                if trimmed.is_empty()
                    || self.proxy_banners.is_proxy_banner(trimmed, &pf.class_name)
                    || should_skip_proxy_stub_text(trimmed, pf.is_placeholder, has_polylines)
                {
                    continue;
                }
                let (wx, wy) = mat.apply(*tx, *ty);
                let h = cap_proxy_text_height(*th, mat.scale_est(), bbox_h);
                self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                    text: trimmed.to_string(),
                    anchor_world: [wx, wy],
                    height_world: h,
                    width_factor: 0.85,
                    rotation_rad: 0.0,
                    align_x: 0.0,
                    align_y: 0.0,
                    underlined: false,
                    primary_font: String::new(),
                    big_font: String::new(),
                    etype: "PROXY",
                    handle: None,
                    is_label: false,
                    label_group: None,
                    group_full_text: None,
                    group_anchor_world: None,
                    style: style_id,
                    clip_id,
                })));
            }
            return true;
        }
        if !self.text_only {
            if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                let p0 = mat.apply(x0, y0);
                let p1 = mat.apply(x1, y0);
                let p2 = mat.apply(x1, y1);
                let p3 = mat.apply(x0, y1);
                let box_style = self.intern_fixed_style(eff_layer, [138, 152, 172]);
                let label_style = self.intern_fixed_style(eff_layer, [110, 125, 145]);
                self.primitives.push(RichPrimitive::StrokePolyline {
                    pts: vec![[p0.0, p0.1], [p1.0, p1.1], [p2.0, p2.1], [p3.0, p3.1]],
                    closed: true,
                    style: box_style,
                    width_mul: 0.9,
                    constant_width_world: 0.0,
                    force_solid: false,
                    explicit_dash_px: Some([5.0, 4.0]),
                    clip_id,
                });
                let sw = ((p1.0 - p0.0).hypot(p1.1 - p0.1) * self.px_per_unit) as f32;
                let sh = ((p3.0 - p0.0).hypot(p3.1 - p0.1) * self.px_per_unit) as f32;
                if sw >= 40.0 && sh >= 18.0 {
                    let label = pf
                        .placeholder_label
                        .unwrap_or_else(|| format!("[PROXY: {}]", pf.class_name));
                    let cx = 0.25 * (p0.0 + p1.0 + p2.0 + p3.0);
                    let cy = 0.25 * (p0.1 + p1.1 + p2.1 + p3.1);
                    let target_px = (sw / (label.chars().count().max(6) as f32 * 0.72))
                        .clamp(7.5, 13.0)
                        .min(sh * 0.38);
                    let h_world = (target_px as f64) / (self.px_per_unit.max(1e-9) * 1.28);
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                        text: label,
                        anchor_world: [cx, cy],
                        height_world: h_world,
                        width_factor: 0.85,
                        rotation_rad: 0.0,
                        align_x: 0.5,
                        align_y: 0.5,
                        underlined: false,
                        primary_font: String::new(),
                        big_font: String::new(),
                        etype: "PLACEHOLDER",
                        handle: None,
                        is_label: false,
                        label_group: None,
                        group_full_text: None,
                        group_anchor_world: None,
                        style: label_style,
                        clip_id,
                    })));
                }
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_block(
        &mut self,
        bname: &str,
        mat: Mat2D,
        parent_color: ResolvedColor,
        parent_lt: &str,
        parent_layer: &str,
        clip_id: Option<u32>,
        cam: &explode_bridge::OrthoCamera3D,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        match crate::check_block_expand(depth, bname, stack) {
            crate::BlockExpandGuard::Allow => {}
            crate::BlockExpandGuard::DepthExceeded => {
                self.depth_truncated_count += 1;
                return;
            }
            crate::BlockExpandGuard::CycleDetected | crate::BlockExpandGuard::EmptyName => {
                return;
            }
        }
        let br_opt = self.doc.block_records.get(bname);
        let is_xref_or_empty = br_opt
            .map(|br| br.flags.is_xref || br.flags.is_xref_overlay || br.entity_handles.is_empty())
            .unwrap_or(true);
        if is_xref_or_empty {
            if let Some(xref) = self.xref_map.get(&bname.to_ascii_lowercase()).copied() {
                let mut eff_mat = if let Some(br) = br_opt {
                    if br.base_point.x.abs() > 1e-9 || br.base_point.y.abs() > 1e-9 {
                        mat.mul(&Mat2D::from_insert(
                            -br.base_point.x,
                            -br.base_point.y,
                            1.0,
                            1.0,
                            0.0,
                        ))
                    } else {
                        mat
                    }
                } else {
                    mat
                };
                let insbase = xref.doc.header.model_space_insertion_base;
                if insbase.x.abs() > 1e-12 || insbase.y.abs() > 1e-12 {
                    eff_mat = eff_mat.mul(&Mat2D::from_insert(
                        -insbase.x,
                        -insbase.y,
                        1.0,
                        1.0,
                        0.0,
                    ));
                }
                let child_xref_map: HashMap<String, &'a ResolvedXref> = xref
                    .children
                    .iter()
                    .map(|c| (c.block_name.to_ascii_lowercase(), c))
                    .collect();
                let (child_lt, child_lt_h) = build_linetype_tables(&xref.doc);
                for (k, v) in child_lt {
                    self.merged_linetypes.entry(k).or_insert(v);
                }
                let child_complex_lt: HashMap<String, &'a LineType> = xref
                    .doc
                    .line_types
                    .iter()
                    .filter(|lt| linetype::is_complex_linetype(lt))
                    .map(|lt| (lt.name.to_ascii_lowercase(), lt))
                    .collect();
                let child_ts_fonts = build_text_style_font_map(&xref.doc);
                let child_sort = SortOrderIndex::build(&xref.doc);

                let old_doc = self.doc;
                let old_decode_ctx =
                    std::mem::replace(&mut self.decode_ctx, Arc::clone(&xref.decode_ctx));
                let old_ls = self.layer_states;
                let old_sort = std::mem::replace(&mut self.sort_index, child_sort);
                let old_ts = std::mem::replace(&mut self.text_styles, xref.text_styles.clone());
                let old_ts_fonts = std::mem::replace(&mut self.text_style_fonts, child_ts_fonts);
                let old_lt_h = std::mem::replace(&mut self.lt_by_handle, child_lt_h);
                let old_complex_lt = std::mem::replace(&mut self.complex_linetypes, child_complex_lt);
                let old_xref_map = std::mem::replace(&mut self.xref_map, child_xref_map);
                let old_xclip_index = std::mem::replace(
                    &mut self.xclip_index,
                    crate::scene_ir::build_xclip_index(&xref.doc),
                );
                let old_anno_scale = std::mem::replace(
                    &mut self.anno_active_scale_name,
                    cad_enablers::document_annotation_scale(&xref.doc).name,
                );
                let old_proxy_banners = std::mem::replace(
                    &mut self.proxy_banners,
                    crate::cad_protocol::ProxyBannerRegistry::from_doc(&xref.doc),
                );
                let old_lt_scale = self.global_lt_scale;

                self.doc = &xref.doc;
                self.layer_states = &xref.layer_states;
                self.global_lt_scale = xref.doc.header.linetype_scale.abs().max(1e-4);

                stack.push(bname.to_string());
                if let Some(mbr) = xref.doc.block_records.get("*Model_Space") {
                    let ordered = self.sort_index.ordered_handles(mbr.handle, &mbr.entity_handles);
                    for h in ordered {
                        if let Some(xe) = xref.doc.get_entity(h) {
                            self.visit_entity(
                                xe,
                                eff_mat,
                                parent_color,
                                parent_lt,
                                parent_layer,
                                clip_id,
                                cam,
                                depth + 1,
                                stack,
                            );
                        }
                    }
                }
                stack.pop();

                self.doc = old_doc;
                self.decode_ctx = old_decode_ctx;
                self.layer_states = old_ls;
                self.sort_index = old_sort;
                self.text_styles = old_ts;
                self.text_style_fonts = old_ts_fonts;
                self.lt_by_handle = old_lt_h;
                self.complex_linetypes = old_complex_lt;
                self.xref_map = old_xref_map;
                self.xclip_index = old_xclip_index;
                self.anno_active_scale_name = old_anno_scale;
                self.proxy_banners = old_proxy_banners;
                self.global_lt_scale = old_lt_scale;
                return;
            }
        }

        let Some(br) = br_opt else {
            return;
        };
        let eff_mat = if br.base_point.x.abs() > 1e-9 || br.base_point.y.abs() > 1e-9 {
            mat.mul(&Mat2D::from_insert(
                -br.base_point.x,
                -br.base_point.y,
                1.0,
                1.0,
                0.0,
            ))
        } else {
            mat
        };
        let ordered = self.sort_index.ordered_handles(br.handle, &br.entity_handles);
        stack.push(bname.to_string());
        for h in ordered {
            if let Some(be) = self.doc.get_entity(h) {
                self.visit_entity(
                    be,
                    eff_mat,
                    parent_color,
                    parent_lt,
                    parent_layer,
                    clip_id,
                    cam,
                    depth + 1,
                    stack,
                );
            }
        }
        stack.pop();
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_entity(
        &mut self,
        e: &EntityType,
        mat: Mat2D,
        parent_color: ResolvedColor,
        parent_lt: &str,
        parent_layer: &str,
        clip_id: Option<u32>,
        cam: &explode_bridge::OrthoCamera3D,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        if depth > crate::MAX_BLOCK_DEPTH {
            self.depth_truncated_count += 1;
            return;
        }
        let c = e.common();
        if c.invisible {
            return;
        }
        let eff_layer: String =
            cad_kernel::effective_child_layer(&c.layer, parent_layer, depth).to_string();
        let eff_layer_lower = eff_layer.to_ascii_lowercase();
        if !self
            .layer_states
            .get(&eff_layer_lower)
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return;
        }
        if !self.vp_frozen_layers.is_empty() && self.vp_frozen_layers.contains(&eff_layer_lower) {
            return;
        }
        if let Some(ref lf) = self.layer_filter {
            if !cad_kernel::is_insert(e) && !lf.contains(&eff_layer_lower) {
                return;
            }
        }

        // Annotative scale visibility & full 2D affine placement override (shift + rotation + scale)
        // shared with `scene_ir` & `inspect`.
        let mut mat = mat;
        let Some(anno_mat) = crate::scene_ir::evaluate_entity_annotative_mat2d(
            self.doc,
            e,
            self.anno_active_scale_name.as_str(),
        ) else {
            return;
        };
        if !anno_mat.is_identity() {
            mat = mat.mul(&Mat2D {
                a: anno_mat.a,
                b: anno_mat.b,
                c: anno_mat.c,
                d: anno_mat.d,
                tx: anno_mat.tx,
                ty: anno_mat.ty,
            });
        }

        // Fast skip for `labels-json` text-only mode
        if self.text_only
            && !cad_kernel::is_insert(e)
            && !matches!(
                e,
                EntityType::Text(_)
                    | EntityType::MText(_)
                    | EntityType::AttributeEntity(_)
                    | EntityType::Dimension(_)
                    | EntityType::Table(_)
                    | EntityType::MultiLeader(_)
                    | EntityType::Tolerance(_)
            )
        {
            return;
        }

        let eff_layer_states = if self.vp_layer_overrides.is_empty() {
            self.layer_states
        } else {
            &self.vp_layer_overrides
        };
        let eff_color = resolve_entity_color(c.color, &eff_layer_lower, eff_layer_states, parent_color);
        let lw_mm_x100 = resolve_lineweight_mm_x100(c.line_weight, &eff_layer_lower, eff_layer_states);
        let mat_scale = mat.scale_est().max(1e-9);
        let px_scale = self.px_per_unit * mat_scale;
        let lt_name = self.resolve_entity_linetype_name(e, &eff_layer_lower, parent_lt);
        let alpha_u8 = resolve_entity_alpha(
            c.transparency,
            &eff_layer_lower,
            eff_layer_states,
            self.parent_alpha,
        );
        // AutoCAD spec: entity linetype scale multiplies `$LTSCALE` (and PaperSpace viewport
        // scale only when `$PSLTSCALE == 0`); block `INSERT` matrix scale does NOT scale dashes.
        let world_lt_scale = (c.linetype_scale.abs().max(1e-4) * self.global_lt_scale * self.vp_lt_scale)
            .clamp(1e-4, 1e6);
        let style_id = self.styles.intern_ref(
            &eff_layer,
            eff_color,
            alpha_u8,
            lw_mm_x100,
            &lt_name,
            (world_lt_scale * 1000.0).round().clamp(1.0, u32::MAX as f64) as u32,
        );
        let handle_hex = || -> Option<String> {
            if c.handle.is_null() {
                None
            } else {
                Some(format!("{:X}", c.handle.value()))
            }
        };

        match e {
            EntityType::Line(l) => {
                let (x0, y0) = cam.project(l.start.x, l.start.y, l.start.z);
                let (x1, y1) = cam.project(l.end.x, l.end.y, l.end.z);
                let p0 = mat.apply(x0, y0);
                let p1 = mat.apply(x1, y1);
                if self.subpixel_cull
                    && (p1.0 - p0.0).abs() * self.px_per_unit < 0.3
                    && (p1.1 - p0.1).abs() * self.px_per_unit < 0.3
                {
                    return;
                }
                self.emit_polyline_with_linetype(
                    vec![[p0.0, p0.1], [p1.0, p1.1]],
                    false,
                    style_id,
                    &lt_name,
                    c.linetype_scale,
                    1.0,
                    0.0,
                    clip_id,
                );
            }
            EntityType::LwPolyline(lp) => {
                if lp.vertices.len() < 2 {
                    return;
                }
                let has_var_w = lp
                    .vertices
                    .iter()
                    .any(|v| v.start_width > 1e-6 || v.end_width > 1e-6);
                let has_bulge = lp.vertices.iter().any(|v| v.bulge.abs() > 1e-6);
                if has_var_w && !has_bulge && lp.constant_width <= 1e-6 {
                    let wverts: Vec<(f64, f64, f64, f64)> = lp
                        .vertices
                        .iter()
                        .map(|v| {
                            let (ox, oy) = crate::ocs_to_wcs_xy(
                                lp.normal,
                                v.location.x,
                                v.location.y,
                                lp.elevation,
                            );
                            let (wx, wy) = mat.apply(ox, oy);
                            (wx, wy, v.start_width * mat_scale, v.end_width * mat_scale)
                        })
                        .collect();
                    let quads = build_var_width_quads(&wverts, lp.is_closed);
                    if !quads.is_empty() {
                        let contours: Vec<Vec<[f64; 2]>> = quads
                            .into_iter()
                            .map(|q| q.into_iter().map(|(x, y)| [x, y]).collect())
                            .collect();
                        self.primitives.push(RichPrimitive::FilledContours {
                            contours,
                            fill_rule: RichFillRule::EvenOdd,
                            use_fill_palette: false,
                            alpha_override: None,
                            gradient: None,
                            style: style_id,
                            clip_id,
                        });
                    }
                    let center_pts: Vec<[f64; 2]> = wverts.iter().map(|v| [v.0, v.1]).collect();
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: center_pts,
                        closed: lp.is_closed,
                        style: style_id,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        clip_id,
                    });
                    return;
                }
                let raw_verts: Vec<(f64, f64, f64)> = lp
                    .vertices
                    .iter()
                    .map(|v| (v.location.x, v.location.y, v.bulge))
                    .collect();
                let world_pts = sample_ocs_bulge_world(
                    &raw_verts,
                    lp.is_closed,
                    lp.normal,
                    lp.elevation,
                    px_scale,
                    &mat,
                );
                let cw_world = if lp.constant_width > 1e-6 {
                    lp.constant_width * mat_scale
                } else {
                    0.0
                };
                self.emit_polyline_with_linetype(
                    world_pts,
                    lp.is_closed,
                    style_id,
                    &lt_name,
                    c.linetype_scale,
                    1.0,
                    cw_world,
                    clip_id,
                );
            }
            EntityType::Polyline2D(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let closed = p.flags.is_closed();
                let raw_verts: Vec<(f64, f64, f64)> = p
                    .vertices
                    .iter()
                    .map(|v| (v.location.x, v.location.y, v.bulge))
                    .collect();
                let wpts = sample_ocs_bulge_world(
                    &raw_verts,
                    closed,
                    p.normal,
                    p.elevation,
                    px_scale,
                    &mat,
                );
                self.emit_polyline_with_linetype(
                    wpts,
                    closed,
                    style_id,
                    &lt_name,
                    c.linetype_scale,
                    1.0,
                    0.0,
                    clip_id,
                );
            }
            EntityType::Polyline3D(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let wpts: Vec<[f64; 2]> = p
                    .vertices
                    .iter()
                    .map(|v| {
                        let (px, py) = cam.project(v.position.x, v.position.y, v.position.z);
                        let (wx, wy) = mat.apply(px, py);
                        [wx, wy]
                    })
                    .collect();
                self.emit_polyline_with_linetype(
                    wpts,
                    p.flags.closed,
                    style_id,
                    &lt_name,
                    c.linetype_scale,
                    1.0,
                    0.0,
                    clip_id,
                );
            }
            EntityType::Polyline(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let wpts: Vec<[f64; 2]> = p
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) = mat.apply(v.location.x, v.location.y);
                        [wx, wy]
                    })
                    .collect();
                self.emit_polyline_with_linetype(
                    wpts,
                    p.flags.is_closed(),
                    style_id,
                    &lt_name,
                    c.linetype_scale,
                    1.0,
                    0.0,
                    clip_id,
                );
            }
            EntityType::Circle(ci) => {
                let r = ci.radius.abs();
                let r_px = r * px_scale;
                if self.subpixel_cull && r_px < 0.25 {
                    return;
                }
                let tilted = ci.normal.x.abs() >= 1e-6 || ci.normal.y.abs() >= 1e-6;
                let (cx, cy) = ocs_xy(ci.normal.z, ci.center.x, ci.center.y);
                let sx = mat.a.hypot(mat.c);
                let sy = mat.b.hypot(mat.d);
                let scale_ref = sx.max(sy).max(1e-9);
                let col_dot = mat.a * mat.b + mat.c * mat.d;
                // Strict 2D similarity (conformal) check: equal column norms AND orthogonal columns!
                // Prevents sheared circles (`S(2,1) * R(45°)`) from being drawn as circles.
                let uniform_scale = (sx - sy).abs() <= 1e-6 * scale_ref
                    && col_dot.abs() <= 1e-6 * scale_ref * scale_ref;
                let is_complex_lt = self.expand_complex_linetypes
                    && self
                        .complex_linetypes
                        .get(&lt_name.to_ascii_lowercase())
                        .map(|lt| linetype::is_complex_linetype(lt))
                        .unwrap_or(false);
                if uniform_scale && !is_complex_lt && !tilted {
                    let (wcx, wcy) = mat.apply(cx, cy);
                    self.primitives.push(RichPrimitive::Circle {
                        center: [wcx, wcy],
                        radius: r * sx,
                        style: style_id,
                        width_mul: 1.0,
                        force_solid: false,
                        clip_id,
                    });
                } else {
                    let steps = ((r_px * TAU / 3.0).ceil() as usize).clamp(12, 72);
                    let mut pts = Vec::with_capacity(steps);
                    for s in 0..steps {
                        let a = TAU * (s as f64) / (steps as f64);
                        let (ox, oy) = if tilted {
                            crate::ocs_to_wcs_xy(
                                ci.normal,
                                ci.center.x + r * a.cos(),
                                ci.center.y + r * a.sin(),
                                ci.center.z,
                            )
                        } else {
                            (cx + r * a.cos(), cy + r * a.sin())
                        };
                        let (wx, wy) = mat.apply(ox, oy);
                        pts.push([wx, wy]);
                    }
                    self.emit_polyline_with_linetype(
                        pts,
                        true,
                        style_id,
                        &lt_name,
                        c.linetype_scale,
                        1.0,
                        0.0,
                        clip_id,
                    );
                }
            }
            EntityType::Arc(ar) => {
                let r = ar.radius.abs();
                let raw_diff = ar.end_angle - ar.start_angle;
                let mut sweep = raw_diff.rem_euclid(TAU);
                if sweep < 1e-6 {
                    if raw_diff.abs() < 1e-4 {
                        return;
                    }
                    sweep = TAU;
                }
                let arc_px = r * sweep * px_scale;
                if self.subpixel_cull && arc_px < 0.3 {
                    return;
                }
                let steps = ((arc_px / 3.0).ceil() as usize).clamp(6, 64);
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let a = ar.start_angle + sweep * (s as f64) / (steps as f64);
                    let (ox, oy) = crate::ocs_to_wcs_xy(
                        ar.normal,
                        ar.center.x + r * a.cos(),
                        ar.center.y + r * a.sin(),
                        ar.center.z,
                    );
                    let (wx, wy) = mat.apply(ox, oy);
                    pts.push([wx, wy]);
                }
                self.emit_polyline_with_linetype(
                    pts,
                    false,
                    style_id,
                    &lt_name,
                    c.linetype_scale,
                    1.0,
                    0.0,
                    clip_id,
                );
            }
            EntityType::Ellipse(el) => {
                let a_len = el.major_axis.x.hypot(el.major_axis.y);
                if a_len < 1e-9 {
                    return;
                }
                let b_len = a_len * el.minor_axis_ratio.abs();
                let rot = el.major_axis.y.atan2(el.major_axis.x);
                let (cr, sr) = (rot.cos(), rot.sin());
                let mut sweep = el.end_parameter - el.start_parameter;
                if sweep <= 1e-9 {
                    sweep += TAU;
                }
                let steps = (((a_len * sweep * px_scale) / 3.0).ceil() as usize).clamp(12, 72);
                let minor_sign = if el.normal.z < 0.0 { -1.0 } else { 1.0 };
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let t = el.start_parameter + sweep * (s as f64) / (steps as f64);
                    let lx = a_len * t.cos();
                    let ly = minor_sign * b_len * t.sin();
                    let wx = el.center.x + lx * cr - ly * sr;
                    let wy = el.center.y + lx * sr + ly * cr;
                    let (mx, my) = mat.apply(wx, wy);
                    pts.push([mx, my]);
                }
                self.emit_polyline_with_linetype(
                    pts,
                    (sweep - TAU).abs() < 1e-3,
                    style_id,
                    &lt_name,
                    c.linetype_scale,
                    1.0,
                    0.0,
                    clip_id,
                );
            }
            EntityType::Spline(sp) => {
                let eval_pts = crate::eval_spline_2d(sp);
                if eval_pts.len() >= 2 {
                    let wpts: Vec<[f64; 2]> = eval_pts
                        .into_iter()
                        .map(|(x, y)| {
                            let (wx, wy) = mat.apply(x, y);
                            [wx, wy]
                        })
                        .collect();
                    self.emit_polyline_with_linetype(
                        wpts,
                        false,
                        style_id,
                        &lt_name,
                        c.linetype_scale,
                        1.0,
                        0.0,
                        clip_id,
                    );
                }
            }
            EntityType::MLine(ml) => {
                let exploded = explode_bridge::explode_acis_or_mline_with_doc(Some(self.doc), e);
                if !exploded.is_empty() {
                    for sub in &exploded {
                        self.visit_entity(
                            sub,
                            mat,
                            eff_color,
                            &lt_name,
                            &eff_layer,
                            clip_id,
                            cam,
                            depth + 1,
                            stack,
                        );
                    }
                } else if ml.vertices.len() >= 2 {
                    let wpts: Vec<[f64; 2]> = ml
                        .vertices
                        .iter()
                        .map(|v| {
                            let (wx, wy) = mat.apply(v.position.x, v.position.y);
                            [wx, wy]
                        })
                        .collect();
                    self.emit_polyline_with_linetype(
                        wpts,
                        (ml.flags.bits() & 2) != 0,
                        style_id,
                        &lt_name,
                        c.linetype_scale,
                        1.0,
                        0.0,
                        clip_id,
                    );
                }
            }
            EntityType::Solid(so) => {
                // AutoCAD SOLID uses bow-tie order: 1, 2, 4, 3
                let p0 = crate::ocs_to_wcs_xy(so.normal, so.first_corner.x, so.first_corner.y, so.first_corner.z);
                let p1 = crate::ocs_to_wcs_xy(so.normal, so.second_corner.x, so.second_corner.y, so.second_corner.z);
                let p2 = crate::ocs_to_wcs_xy(so.normal, so.fourth_corner.x, so.fourth_corner.y, so.fourth_corner.z);
                let p3 = crate::ocs_to_wcs_xy(so.normal, so.third_corner.x, so.third_corner.y, so.third_corner.z);
                let w0 = mat.apply(p0.0, p0.1);
                let w1 = mat.apply(p1.0, p1.1);
                let w2 = mat.apply(p2.0, p2.1);
                let w3 = mat.apply(p3.0, p3.1);
                self.primitives.push(RichPrimitive::FilledContours {
                    contours: vec![vec![[w0.0, w0.1], [w1.0, w1.1], [w2.0, w2.1], [w3.0, w3.1]]],
                    fill_rule: RichFillRule::EvenOdd,
                    use_fill_palette: true,
                    alpha_override: None,
                    gradient: None,
                    style: style_id,
                    clip_id,
                });
            }
            EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_)
            | EntityType::Face3D(_) => {
                let edges = crate::fidelity_ext::collect_mesh_wireframe_edges(e);
                if !edges.is_empty() {
                    let segments: Vec<([f64; 2], [f64; 2])> = edges
                        .into_iter()
                        .map(|(a, b)| {
                            let wa = mat.apply(a.0, a.1);
                            let wb = mat.apply(b.0, b.1);
                            ([wa.0, wa.1], [wb.0, wb.1])
                        })
                        .collect();
                    self.primitives.push(RichPrimitive::StrokeSegments(Box::new(crate::rich_ir::StrokeSegmentsData {
                        segments,
                        style: style_id,
                        width_mul: 1.0,
                        force_solid: false,
                        hatch_clip_loops: None,
                        hatch_tiling: None,
                        clip_id,
                    })));
                }
            }
            EntityType::Hatch(h) => {
                if self.subpixel_cull && h.paths.len() > 2048 {
                    return;
                }
                let polydisplay = if h.is_mpolygon {
                    self.doc
                        .drawing_variable("POLYDISPLAY")
                        .and_then(|v| v.trim().parse::<i32>().ok())
                } else {
                    None
                };
                let (mp_dx, mp_dy) = if h.is_mpolygon {
                    (h.mpolygon_x_direction.x, h.mpolygon_x_direction.y)
                } else {
                    (0.0, 0.0)
                };
                let mut wcs_xmin = f64::INFINITY;
                let mut wcs_ymin = f64::INFINITY;
                let mut wcs_xmax = f64::NEG_INFINITY;
                let mut wcs_ymax = f64::NEG_INFINITY;
                let loops: Vec<Vec<[f64; 2]>> = crate::hatch_boundary_loops_2d(h)
                    .into_iter()
                    .take(2048)
                    .filter_map(|ring| {
                        let pts: Vec<[f64; 2]> = ring
                            .into_iter()
                            .map(|(ox, oy)| {
                                let tx = ox + mp_dx;
                                let ty = oy + mp_dy;
                                wcs_xmin = wcs_xmin.min(tx);
                                wcs_ymin = wcs_ymin.min(ty);
                                wcs_xmax = wcs_xmax.max(tx);
                                wcs_ymax = wcs_ymax.max(ty);
                                let (wx, wy) = mat.apply(tx, ty);
                                [wx, wy]
                            })
                            .collect();
                        (pts.len() >= 3).then_some(pts)
                    })
                    .collect();
                // For `MPOLYGON`, stroke boundary loops + `mpolygon_invalid_loops` unless `POLYDISPLAY == 1` (fill only).
                if h.is_mpolygon && polydisplay != Some(1) {
                    for ring in &loops {
                        self.primitives.push(RichPrimitive::StrokePolyline {
                            pts: ring.clone(),
                            closed: true,
                            style: style_id,
                            width_mul: 1.0,
                            constant_width_world: 0.0,
                            force_solid: false,
                            explicit_dash_px: None,
                            clip_id,
                        });
                    }
                    if !h.mpolygon_invalid_loops.is_empty() {
                        let mut inv_h = h.as_ref().clone();
                        inv_h.paths = h.mpolygon_invalid_loops.clone();
                        for ring in crate::hatch_boundary_loops_2d(&inv_h).into_iter().take(512) {
                            let pts: Vec<[f64; 2]> = ring
                                .into_iter()
                                .map(|(ox, oy)| {
                                    let (wx, wy) = mat.apply(ox + mp_dx, oy + mp_dy);
                                    [wx, wy]
                                })
                                .collect();
                            if pts.len() >= 2 {
                                self.primitives.push(RichPrimitive::StrokePolyline {
                                    pts,
                                    closed: true,
                                    style: style_id,
                                    width_mul: 1.0,
                                    constant_width_world: 0.0,
                                    force_solid: false,
                                    explicit_dash_px: None,
                                    clip_id,
                                });
                            }
                        }
                    }
                }
                if !loops.is_empty() && !(h.is_mpolygon && polydisplay == Some(2)) {
                    let fill_rule = match h.style {
                        HatchStyleType::Ignore => RichFillRule::Winding,
                        _ => RichFillRule::EvenOdd,
                    };
                    let mp_solid = h.is_mpolygon
                        && (h.is_solid || h.pattern.name.trim().eq_ignore_ascii_case("SOLID"));
                    if h.is_solid || mp_solid || h.gradient_color.enabled {
                        let mut gradient_meta: Option<GradientFillMeta> = None;
                        let fill_style =
                            if h.gradient_color.enabled && !h.gradient_color.colors.is_empty() {
                                let gc0 = resolve_entity_color(
                                    h.gradient_color.colors[0].color,
                                    &eff_layer_lower,
                                    self.layer_states,
                                    parent_color,
                                );
                                if h.gradient_color.colors.len() >= 2 {
                                    let gc1 = resolve_entity_color(
                                        h.gradient_color.colors[h.gradient_color.colors.len() - 1]
                                            .color,
                                        &eff_layer_lower,
                                        self.layer_states,
                                        parent_color,
                                    );
                                    let (ox0, oy0) =
                                        crate::ocs_to_wcs_xy(h.normal, 0.0, 0.0, h.elevation);
                                    let (ox1, oy1) = crate::ocs_to_wcs_xy(
                                        h.normal,
                                        h.gradient_color.angle.cos(),
                                        h.gradient_color.angle.sin(),
                                        h.elevation,
                                    );
                                    let w0 = mat.apply(ox0, oy0);
                                    let w1 = mat.apply(ox1, oy1);
                                    let world_ang = (w1.1 - w0.1).atan2(w1.0 - w0.0);
                                    gradient_meta = Some(GradientFillMeta {
                                        color0: gc0,
                                        color1: gc1,
                                        angle_rad: world_ang,
                                    });
                                }
                                self.styles.intern(StyleEntry {
                                    layer_name: eff_layer.clone(),
                                    color: gc0,
                                    alpha: alpha_u8,
                                    lineweight_mm_x100: lw_mm_x100,
                                    linetype_name: "continuous".to_string(),
                                    linetype_scale_x1000: 1000,
                                })
                            } else if h.is_mpolygon {
                                let mp_col = resolve_entity_color(
                                    h.mpolygon_hatch_color,
                                    &eff_layer_lower,
                                    self.layer_states,
                                    parent_color,
                                );
                                self.styles.intern(StyleEntry {
                                    layer_name: eff_layer.clone(),
                                    color: mp_col,
                                    alpha: alpha_u8,
                                    lineweight_mm_x100: lw_mm_x100,
                                    linetype_name: "continuous".to_string(),
                                    linetype_scale_x1000: 1000,
                                })
                            } else {
                                style_id
                            };
                        self.primitives.push(RichPrimitive::FilledContours {
                            contours: loops,
                            fill_rule,
                            use_fill_palette: true,
                            alpha_override: None,
                            gradient: gradient_meta.map(Box::new),
                            style: fill_style,
                            clip_id,
                        });
                    } else if self.generate_hatch_patterns && !self.mega_guard {
                        // Extract analytical continuous parallel line families for native PDF Tiling Patterns.
                        let hatch_tiling: Option<Vec<HatchTilingLine>> =
                            if !h.pattern.lines.is_empty() && h.pattern.lines.len() <= 4 {
                                let mut families = Vec::with_capacity(h.pattern.lines.len());
                                let mut all_continuous = true;
                                for pl in &h.pattern.lines {
                                    if pl.dash_lengths.iter().any(|&d| d < -1e-9) {
                                        all_continuous = false;
                                        break;
                                    }
                                    let bx = pl.base_point.x;
                                    let by = pl.base_point.y;
                                    let dx = pl.angle.cos();
                                    let dy = pl.angle.sin();
                                    let (obx, oby) =
                                        crate::ocs_to_wcs_xy(h.normal, bx, by, h.elevation);
                                    let (odx, ody) = crate::ocs_to_wcs_xy(
                                        h.normal,
                                        bx + dx,
                                        by + dy,
                                        h.elevation,
                                    );
                                    let (oox, ooy) = crate::ocs_to_wcs_xy(
                                        h.normal,
                                        bx + pl.offset.x,
                                        by + pl.offset.y,
                                        h.elevation,
                                    );
                                    let wb = mat.apply(obx, oby);
                                    let wd = mat.apply(odx, ody);
                                    let wo = mat.apply(oox, ooy);
                                    let ux = wd.0 - wb.0;
                                    let uy = wd.1 - wb.1;
                                    let ulen = ux.hypot(uy);
                                    if ulen <= 1e-9 {
                                        all_continuous = false;
                                        break;
                                    }
                                    let (unx, uny) = (ux / ulen, uy / ulen);
                                    let ox = wo.0 - wb.0;
                                    let oy = wo.1 - wb.1;
                                    let spacing = (unx * oy - uny * ox).abs();
                                    if !spacing.is_finite() || spacing <= 1e-6 {
                                        all_continuous = false;
                                        break;
                                    }
                                    families.push(HatchTilingLine {
                                        angle_rad: uny.atan2(unx),
                                        spacing_world: spacing,
                                        origin_world: [wb.0, wb.1],
                                    });
                                }
                                if all_continuous && !families.is_empty() {
                                    Some(families)
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                        const MAX_TOTAL_HATCH_SEGMENTS: usize = 500_000;
                        let rem_hatch_segs = MAX_TOTAL_HATCH_SEGMENTS
                            .saturating_sub(self.hatch_segments_total)
                            .min(3500);
                        if rem_hatch_segs > 0 {
                            if let Some(pat_segs) = generate_hatch_pattern_segments(
                                h,
                                (wcs_xmin, wcs_ymin, wcs_xmax, wcs_ymax),
                                px_scale,
                                rem_hatch_segs,
                            ) {
                                let segments: Vec<([f64; 2], [f64; 2])> = pat_segs
                                    .into_iter()
                                    .map(|((x0, y0), (x1, y1))| {
                                        let w0 = mat.apply(x0, y0);
                                        let w1 = mat.apply(x1, y1);
                                        ([w0.0, w0.1], [w1.0, w1.1])
                                    })
                                    .collect();
                                if !segments.is_empty() {
                                    self.hatch_segments_total =
                                        self.hatch_segments_total.saturating_add(segments.len());
                                    self.primitives.push(RichPrimitive::StrokeSegments(Box::new(crate::rich_ir::StrokeSegmentsData {
                                        segments,
                                        style: style_id,
                                        width_mul: 0.62,
                                        force_solid: true,
                                        hatch_clip_loops: Some((loops, fill_rule)),
                                        hatch_tiling,
                                        clip_id,
                                    })));
                                }
                            } else {
                                self.primitives.push(RichPrimitive::FilledContours {
                                    contours: loops,
                                    fill_rule: RichFillRule::EvenOdd,
                                    use_fill_palette: false,
                                    alpha_override: Some(36),
                                    gradient: None,
                                    style: style_id,
                                    clip_id,
                                });
                            }
                        } else {
                            self.primitives.push(RichPrimitive::FilledContours {
                                contours: loops,
                                fill_rule: RichFillRule::EvenOdd,
                                use_fill_palette: false,
                                alpha_override: Some(36),
                                gradient: None,
                                style: style_id,
                                clip_id,
                            });
                        }
                    } else {
                        self.primitives.push(RichPrimitive::FilledContours {
                            contours: loops,
                            fill_rule: RichFillRule::EvenOdd,
                            use_fill_palette: false,
                            alpha_override: Some(36),
                            gradient: None,
                            style: style_id,
                            clip_id,
                        });
                    }
                }
            }
            EntityType::Leader(ld) => {
                if ld.vertices.len() >= 2 {
                    let wpts: Vec<[f64; 2]> = ld
                        .vertices
                        .iter()
                        .map(|v| {
                            let (ox, oy) = crate::ocs_to_wcs_xy(ld.normal, v.x, v.y, v.z);
                            let (wx, wy) = mat.apply(ox, oy);
                            [wx, wy]
                        })
                        .collect();
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: wpts,
                        closed: false,
                        style: style_id,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: true,
                        explicit_dash_px: None,
                        clip_id,
                    });
                }
            }
            EntityType::MultiLeader(ml) => {
                if !self.text_only {
                    for root in &ml.context.leader_roots {
                        let conn = mat.apply(root.connection_point.x, root.connection_point.y);
                        for line in &root.lines {
                            let mut wpts: Vec<[f64; 2]> = line
                                .points
                                .iter()
                                .map(|p| {
                                    let (wx, wy) = mat.apply(p.x, p.y);
                                    [wx, wy]
                                })
                                .collect();
                            if !wpts.is_empty() {
                                let last = wpts[wpts.len() - 1];
                                if (last[0] - conn.0).hypot(last[1] - conn.1) > 1e-6 {
                                    wpts.push([conn.0, conn.1]);
                                }
                                if wpts.len() >= 2 {
                                    let tip = wpts[0];
                                    let nxt = wpts[1];
                                    self.primitives.push(RichPrimitive::StrokePolyline {
                                        pts: wpts,
                                        closed: false,
                                        style: style_id,
                                        width_mul: 1.0,
                                        constant_width_world: 0.0,
                                        force_solid: true,
                                        explicit_dash_px: None,
                                        clip_id,
                                    });
                                    let dx = nxt[0] - tip[0];
                                    let dy = nxt[1] - tip[1];
                                    let d = dx.hypot(dy);
                                    if d > 1e-6 {
                                        let alen = (5.0 / self.px_per_unit.max(1e-9)).min(d * 0.35);
                                        let ux = dx / d;
                                        let uy = dy / d;
                                        let px = -uy;
                                        let py = ux;
                                        let bx = tip[0] + ux * alen;
                                        let by = tip[1] + uy * alen;
                                        let aw = alen * 0.32;
                                        self.primitives.push(RichPrimitive::FilledContours {
                                            contours: vec![vec![
                                                tip,
                                                [bx + px * aw, by + py * aw],
                                                [bx - px * aw, by - py * aw],
                                            ]],
                                            fill_rule: RichFillRule::EvenOdd,
                                            use_fill_palette: false,
                                            alpha_override: Some(255),
                                            gradient: None,
                                            style: style_id,
                                            clip_id,
                                        });
                                    }
                                }
                            }
                        }
                        let ld = root.landing_distance.abs();
                        if ld > 1e-6 {
                            let end = mat.apply(
                                root.connection_point.x + root.direction.x * ld,
                                root.connection_point.y + root.direction.y * ld,
                            );
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: vec![[conn.0, conn.1], [end.0, end.1]],
                                closed: false,
                                style: style_id,
                                width_mul: 1.0,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                clip_id,
                            });
                        }
                    }
                }
                let txt = self.decode_ctx.strip_mtext(&ml.context.text_string, "");
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(ml.context.text_location.x, ml.context.text_location.y);
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                        text: txt,
                        anchor_world: [wx, wy],
                        height_world: ml.context.text_height * mat_scale,
                        width_factor: 0.78,
                        rotation_rad: 0.0,
                        align_x: 0.0,
                        align_y: 0.5,
                        underlined: false,
                        primary_font: String::new(),
                        big_font: String::new(),
                        etype: "MULTILEADER",
                        handle: handle_hex(),
                        is_label: true,
                        label_group: None,
                        group_full_text: None,
                        group_anchor_world: None,
                        style: style_id,
                        clip_id,
                    })));
                }
            }
            EntityType::Dimension(d) => {
                let base = d.base();
                let bname = base.block_name.trim();
                if !bname.is_empty() && self.doc.block_records.get(bname).is_some() {
                    let prev_alpha = self.parent_alpha;
                    self.parent_alpha = alpha_u8;
                    self.visit_block(
                        bname,
                        mat,
                        eff_color,
                        &lt_name,
                        &eff_layer,
                        clip_id,
                        cam,
                        depth,
                        stack,
                    );
                    self.parent_alpha = prev_alpha;
                } else {
                    let exploded = explode_bridge::explode_blockless_dimension(self.doc, e);
                    if !exploded.is_empty() {
                        self.exploded_fallbacks += 1;
                        for sub in &exploded {
                            self.visit_entity(
                                sub,
                                mat,
                                eff_color,
                                &lt_name,
                                &eff_layer,
                                clip_id,
                                cam,
                                depth + 1,
                                stack,
                            );
                        }
                    } else {
                        let eff = crate::effective_dim(self.doc, d, mat_scale);
                        let shown = eff.shown_text;
                        if !shown.is_empty() {
                            let (wx, wy) =
                                mat.apply(base.text_middle_point.x, base.text_middle_point.y);
                            let trot = effective_text_rot(base.text_rotation, base.normal.z, &mat);
                            let dim_h = if self.doc.header.text_height > 0.0 {
                                self.doc.header.text_height
                            } else {
                                2.5
                            };
                            self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                                text: shown,
                                anchor_world: [wx, wy],
                                height_world: dim_h * mat_scale,
                                width_factor: 0.8,
                                rotation_rad: trot,
                                align_x: 0.5,
                                align_y: 0.5,
                                underlined: false,
                                primary_font: String::new(),
                                big_font: String::new(),
                                etype: "DIMENSION",
                                handle: handle_hex(),
                                is_label: true,
                                label_group: None,
                                group_full_text: None,
                                group_anchor_world: None,
                                style: style_id,
                                clip_id,
                            })));
                        }
                    }
                }
            }
            EntityType::Table(tb) => {
                let has_blk = !tb.block_name.is_empty()
                    && self
                        .doc
                        .block_records
                        .get(&tb.block_name)
                        .map(|br| !br.entity_handles.is_empty())
                        .unwrap_or(false);
                if has_blk {
                    let tmat = mat.mul(&Mat2D::from_insert(
                        tb.insertion_point.x,
                        tb.insertion_point.y,
                        1.0,
                        1.0,
                        0.0,
                    ));
                    let prev_alpha = self.parent_alpha;
                    self.parent_alpha = alpha_u8;
                    self.visit_block(
                        &tb.block_name,
                        tmat,
                        eff_color,
                        &lt_name,
                        &eff_layer,
                        clip_id,
                        cam,
                        depth,
                        stack,
                    );
                    self.parent_alpha = prev_alpha;
                } else if let Some(layout) = MergedTableLayout::from_table_with_doc(Some(self.doc), tb) {
                    if !self.text_only {
                        for ((x0, y0), (x1, y1)) in layout.horiz_segments_world() {
                            let w0 = mat.apply(x0, y0);
                            let w1 = mat.apply(x1, y1);
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: vec![[w0.0, w0.1], [w1.0, w1.1]],
                                closed: false,
                                style: style_id,
                                width_mul: 0.85,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                clip_id,
                            });
                        }
                        for ((x0, y0), (x1, y1)) in layout.vert_segments_world() {
                            let w0 = mat.apply(x0, y0);
                            let w1 = mat.apply(x1, y1);
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: vec![[w0.0, w0.1], [w1.0, w1.1]],
                                closed: false,
                                style: style_id,
                                width_mul: 0.85,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                clip_id,
                            });
                        }
                    }
                    let base_ch = layout.base_text_height(tb);
                    let tb_rot = effective_text_rot(layout.rotation_rad, tb.normal.z, &mat);
                    for (ri, row) in tb.rows.iter().enumerate() {
                        for (ci, cell) in row.cells.iter().enumerate() {
                            let Some((rx0, ry_top, rx1, ry_bot)) = layout.anchor_rect(ri, ci) else {
                                continue;
                            };
                            let ctxt = resolve_table_cell_text(self.doc, cell);
                            if !ctxt.is_empty() {
                                let cw = (rx1 - rx0).abs().max(1.0);
                                let rh = (ry_top - ry_bot).abs().max(1.0);
                                let cx = 0.5 * (rx0 + rx1);
                                let cy = 0.5 * (ry_top + ry_bot);
                                let wf = 0.80f64;
                                let (eff_ch, wrapped) =
                                    fit_table_cell_lines(&ctxt, cw, rh, base_ch, wf);
                                let line_step = eff_ch * 1.24;
                                let n_l = wrapped.len() as f64;
                                let grp = if wrapped.len() > 1 {
                                    self.next_label_group = self.next_label_group.wrapping_add(1);
                                    Some(self.next_label_group)
                                } else {
                                    None
                                };
                                let (tcx, tcy) = layout.to_world(cx, cy);
                                let center_w = mat.apply(tcx, tcy);
                                for (li, line) in wrapped.iter().enumerate() {
                                    let dy = ((n_l - 1.0) * 0.5 - (li as f64)) * line_step;
                                    let (tlx, tly) = layout.to_world(cx, cy + dy);
                                    let (wx, wy) = mat.apply(tlx, tly);
                                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                                        text: line.clone(),
                                        anchor_world: [wx, wy],
                                        height_world: eff_ch * mat_scale,
                                        width_factor: wf,
                                        rotation_rad: tb_rot,
                                        align_x: 0.5,
                                        align_y: 0.5,
                                        underlined: false,
                                        primary_font: String::new(),
                                        big_font: String::new(),
                                        etype: "TABLE",
                                        handle: handle_hex(),
                                        is_label: true,
                                        label_group: grp,
                                        group_full_text: if li == 0 && grp.is_some() {
                                            Some(ctxt.clone())
                                        } else {
                                            None
                                        },
                                        group_anchor_world: if li == 0 && grp.is_some() {
                                            Some([center_w.0, center_w.1])
                                        } else {
                                            None
                                        },
                                        style: style_id,
                                        clip_id,
                                    })));
                                }
                            }
                        }
                    }
                } else {
                    self.note_unsupported("ACAD_TABLE_EMPTY");
                }
            }
            EntityType::Text(t) => {
                let sfont = self.style_font_name(&t.style);
                let field_txt = self.decode_ctx.resolve_entity_field_text(
                    self.doc,
                    t.common.xdictionary_handle,
                    sfont,
                );
                let underlined = cad_text_has_underline(field_txt.as_deref().unwrap_or(&t.value));
                let txt = field_txt
                    .unwrap_or_else(|| self.decode_ctx.decode_text(&t.value, sfont))
                    .trim()
                    .to_string();
                if !txt.is_empty() {
                    let v_align_default = match t.vertical_alignment {
                        TextVerticalAlignment::Top => 1.0f32,
                        TextVerticalAlignment::Middle => 0.5f32,
                        _ => 0.0f32,
                    };
                    let (base_wf, eff_h) = resolve_style_wf_h(
                        &self.text_styles,
                        &t.style,
                        Some(t.width_factor),
                        t.height,
                        0.88,
                    );
                    let (wf, eff_h_final, align_x, align_y) = match t.horizontal_alignment {
                        TextHorizontalAlignment::Center => (base_wf, eff_h, 0.5f32, v_align_default),
                        TextHorizontalAlignment::Middle => (base_wf, eff_h, 0.5f32, 0.5f32),
                        TextHorizontalAlignment::Right => (base_wf, eff_h, 1.0f32, v_align_default),
                        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
                            let p0 = t.insertion_point;
                            let p1 = t.alignment_point.unwrap_or(p0);
                            let span = (p1.x - p0.x).hypot(p1.y - p0.y);
                            let vis_units: f64 = txt
                                .chars()
                                .map(|ch| if ch.is_ascii() { 0.58 } else { 1.00 })
                                .sum::<f64>()
                                .max(0.5);
                            if span > 1e-3 && eff_h > 1e-6 {
                                let ratio = span / (vis_units * eff_h * 0.96);
                                if t.horizontal_alignment == TextHorizontalAlignment::Aligned {
                                    // Aligned scales both height and width proportionally to fit the baseline span
                                    let scale = ratio.clamp(0.30, 1.35);
                                    (base_wf.min(1.0), eff_h * scale, 0.0f32, v_align_default)
                                } else {
                                    // Fit preserves height and compresses/expands horizontal width_factor
                                    let fit_wf = ratio.clamp(0.25, 1.40);
                                    (fit_wf, eff_h, 0.0f32, v_align_default)
                                }
                            } else {
                                (base_wf, eff_h, 0.0f32, v_align_default)
                            }
                        }
                        _ => (base_wf, eff_h, 0.0f32, v_align_default),
                    };
                    let (ox, oy) = text_anchor_ocs(t);
                    let (wx, wy) = mat.apply(ox, oy);
                    let trot = effective_text_rot(t.rotation, t.normal.z, &mat);
                    let (pf, bf) = self.style_font_pair(&t.style);
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                        text: txt,
                        anchor_world: [wx, wy],
                        height_world: eff_h_final * mat_scale,
                        width_factor: wf,
                        rotation_rad: trot,
                        align_x,
                        align_y,
                        underlined,
                        primary_font: pf,
                        big_font: bf,
                        etype: "TEXT",
                        handle: handle_hex(),
                        is_label: true,
                        label_group: None,
                        group_full_text: None,
                        group_anchor_world: None,
                        style: style_id,
                        clip_id,
                    })));
                }
            }
            EntityType::MText(m) => {
                let sfont = self.style_font_name(&m.style).to_string();
                let field_txt = self.decode_ctx.resolve_entity_field_text(
                    self.doc,
                    m.common.xdictionary_handle,
                    &sfont,
                );
                let underlined = cad_text_has_underline(field_txt.as_deref().unwrap_or(&m.value));
                let raw = field_txt
                    .unwrap_or_else(|| self.decode_ctx.decode_text(&m.value, &sfont));
                let (base_wf, base_h) =
                    resolve_style_wf_h(&self.text_styles, &m.style, None, m.height, 0.78);
                let (h_eff, wf) = parse_mtext_leading_hw(&raw, base_h, base_wf);

                let mtext_style = if let Some(aci) = extract_mtext_inline_aci(&raw) {
                    let oc = match aci {
                        0 => Color::ByBlock,
                        256 => Color::ByLayer,
                        idx => Color::from_index(idx),
                    };
                    let mc =
                        resolve_entity_color(oc, &eff_layer_lower, self.layer_states, parent_color);
                    self.styles.intern(StyleEntry {
                        layer_name: eff_layer.clone(),
                        color: mc,
                        alpha: alpha_u8,
                        lineweight_mm_x100: lw_mm_x100,
                        linetype_name: "continuous".to_string(),
                        linetype_scale_x1000: 1000,
                    })
                } else {
                    style_id
                };

                let lines = wrap_mtext_lines_with_ctx(
                    &self.decode_ctx,
                    &sfont,
                    &raw,
                    h_eff,
                    wf,
                    m.rectangle_width,
                );
                if lines.is_empty() {
                    return;
                }
                let (align_x, v_mode) = match m.attachment_point {
                    AttachmentPoint::TopLeft => (0.0f32, 0u8),
                    AttachmentPoint::TopCenter => (0.5f32, 0u8),
                    AttachmentPoint::TopRight => (1.0f32, 0u8),
                    AttachmentPoint::MiddleLeft => (0.0f32, 1u8),
                    AttachmentPoint::MiddleCenter => (0.5f32, 1u8),
                    AttachmentPoint::MiddleRight => (1.0f32, 1u8),
                    AttachmentPoint::BottomLeft => (0.0f32, 2u8),
                    AttachmentPoint::BottomCenter => (0.5f32, 2u8),
                    AttachmentPoint::BottomRight => (1.0f32, 2u8),
                };
                let h_world = h_eff * mat_scale;
                let sp_fac = if m.line_spacing_factor.is_finite() && m.line_spacing_factor > 0.1 {
                    m.line_spacing_factor.clamp(0.5, 3.0)
                } else {
                    1.0
                };
                let line_step = h_eff * 1.48 * sp_fac;
                let n_lines = lines.len() as f64;
                let cr = m.rotation.cos();
                let sr = m.rotation.sin();
                let mrot = effective_text_rot(m.rotation, m.normal.z, &mat);
                let (pf, bf) = self.style_font_pair(&m.style);
                let grp = if lines.len() > 1 {
                    self.next_label_group = self.next_label_group.wrapping_add(1);
                    Some(self.next_label_group)
                } else {
                    None
                };
                let full_text = if grp.is_some() {
                    Some(self.decode_ctx.strip_mtext(&raw, ""))
                } else {
                    None
                };
                let orig_anchor = mat.apply(m.insertion_point.x, m.insertion_point.y);
                for (li, line) in lines.iter().enumerate() {
                    let local_dy = match v_mode {
                        0 => -((li as f64) + 0.5) * line_step,
                        1 => ((n_lines - 1.0) * 0.5 - (li as f64)) * line_step,
                        _ => ((n_lines - 1.0) - (li as f64) + 0.5) * line_step,
                    };
                    let lx = m.insertion_point.x - local_dy * sr;
                    let ly = m.insertion_point.y + local_dy * cr;
                    let (wx, wy) = mat.apply(lx, ly);
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                        text: line.clone(),
                        anchor_world: [wx, wy],
                        height_world: h_world,
                        width_factor: wf,
                        rotation_rad: mrot,
                        align_x,
                        align_y: 0.5,
                        underlined,
                        primary_font: pf.clone(),
                        big_font: bf.clone(),
                        etype: "MTEXT",
                        handle: handle_hex(),
                        is_label: true,
                        label_group: grp,
                        group_full_text: if li == 0 { full_text.clone() } else { None },
                        group_anchor_world: if li == 0 && grp.is_some() {
                            Some([orig_anchor.0, orig_anchor.1])
                        } else {
                            None
                        },
                        style: mtext_style,
                        clip_id,
                    })));
                }
            }
            EntityType::AttributeEntity(att) => {
                if att.flags.invisible {
                    return;
                }
                let underlined = cad_text_has_underline(&att.value);
                let txt = self.decode_ctx.extract_attrib_text(
                    self.doc,
                    att,
                    self.style_font_name(&att.text_style),
                );
                if !txt.is_empty() {
                    let (wf, eff_h) = resolve_style_wf_h(
                        &self.text_styles,
                        &att.text_style,
                        Some(att.width_factor),
                        att.height,
                        0.88,
                    );
                    let v_align = match att.vertical_alignment {
                        AttVAlign::Top => 1.0f32,
                        AttVAlign::Middle => 0.5f32,
                        _ => 0.0f32,
                    };
                    let (align_x, align_y, use_ap) = match att.horizontal_alignment {
                        AttHAlign::Center => (0.5f32, v_align, true),
                        AttHAlign::Middle => (0.5f32, 0.5f32, true),
                        AttHAlign::Right => (1.0f32, v_align, true),
                        _ => (
                            0.0f32,
                            v_align,
                            matches!(att.vertical_alignment, AttVAlign::Top | AttVAlign::Middle),
                        ),
                    };
                    let ap_ok = use_ap
                        && (att.alignment_point.x.abs() > 1e-6
                            || att.alignment_point.y.abs() > 1e-6);
                    let pt = if ap_ok {
                        att.alignment_point
                    } else {
                        att.insertion_point
                    };
                    let (ox, oy) = crate::ocs_to_wcs_xy(att.normal, pt.x, pt.y, pt.z);
                    let (wx, wy) = mat.apply(ox, oy);
                    let arot = effective_text_rot(att.rotation, att.normal.z, &mat);
                    let (pf, bf) = self.style_font_pair(&att.text_style);
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                        text: txt,
                        anchor_world: [wx, wy],
                        height_world: eff_h * mat_scale,
                        width_factor: wf,
                        rotation_rad: arot,
                        align_x,
                        align_y,
                        underlined,
                        primary_font: pf,
                        big_font: bf,
                        etype: "ATTRIB",
                        handle: handle_hex(),
                        is_label: true,
                        label_group: None,
                        group_full_text: None,
                        group_anchor_world: None,
                        style: style_id,
                        clip_id,
                    })));
                }
            }
            EntityType::AttributeDefinition(attdef) => {
                // Standalone template ATTDEF (depth == 0) OR constant ATTDEF instantiated inside an INSERT
                // (`flags.constant && !flags.invisible`, where AutoCAD never emits a separate ATTRIB).
                let is_const_inst = depth > 0 && attdef.flags.constant && !attdef.flags.invisible;
                let is_top_tpl = depth == 0 && !attdef.flags.invisible;
                if is_const_inst || is_top_tpl {
                    let raw_val = if is_const_inst {
                        &attdef.default_value
                    } else if !attdef.default_value.trim().is_empty() {
                        &attdef.default_value
                    } else {
                        &attdef.tag
                    };
                    let underlined = cad_text_has_underline(raw_val);
                    let txt = if is_const_inst || !attdef.default_value.trim().is_empty() || attdef.embedded_mtext.is_some() {
                        self.decode_ctx.extract_attdef_text(
                            self.doc,
                            attdef,
                            self.style_font_name(&attdef.text_style),
                            raw_val,
                        )
                    } else {
                        self.decode_ctx
                            .decode_text(&attdef.tag, self.style_font_name(&attdef.text_style))
                            .trim()
                            .to_string()
                    };
                    if !txt.is_empty() {
                        let (wf, eff_h) = resolve_style_wf_h(
                            &self.text_styles,
                            &attdef.text_style,
                            Some(attdef.width_factor),
                            attdef.height,
                            0.88,
                        );
                        let v_align = match attdef.vertical_alignment {
                            AttVAlign::Top => 1.0f32,
                            AttVAlign::Middle => 0.5f32,
                            _ => 0.0f32,
                        };
                        let (align_x, align_y, use_ap) = match attdef.horizontal_alignment {
                            AttHAlign::Center => (0.5f32, v_align, true),
                            AttHAlign::Middle => (0.5f32, 0.5f32, true),
                            AttHAlign::Right => (1.0f32, v_align, true),
                            _ => (
                                0.0f32,
                                v_align,
                                matches!(
                                    attdef.vertical_alignment,
                                    AttVAlign::Top | AttVAlign::Middle
                                ),
                            ),
                        };
                        let ap_ok = use_ap
                            && (attdef.alignment_point.x.abs() > 1e-6
                                || attdef.alignment_point.y.abs() > 1e-6);
                        let pt = if ap_ok {
                            attdef.alignment_point
                        } else {
                            attdef.insertion_point
                        };
                        let (ox, oy) = crate::ocs_to_wcs_xy(attdef.normal, pt.x, pt.y, pt.z);
                        let (wx, wy) = mat.apply(ox, oy);
                        let arot = effective_text_rot(attdef.rotation, attdef.normal.z, &mat);
                        let (pf, bf) = self.style_font_pair(&attdef.text_style);
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: txt,
                            anchor_world: [wx, wy],
                            height_world: eff_h * mat_scale,
                            width_factor: wf,
                            rotation_rad: arot,
                            align_x,
                            align_y,
                            underlined,
                            primary_font: pf,
                            big_font: bf,
                            etype: "ATTDEF",
                            handle: handle_hex(),
                            is_label: true,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: style_id,
                            clip_id,
                        })));
                    }
                }
            }
            EntityType::Tolerance(tol) => {
                let gdt_rows = crate::protocol::parse_gdt_tolerance_text(&tol.text);
                let base_rot = tol.direction.y.atan2(tol.direction.x);
                let cr = base_rot.cos();
                let sr = base_rot.sin();
                let rot = effective_text_rot(base_rot, 1.0, &mat);
                // Scale-adaptive FCF text height from $DIMTXT * $DIMSCALE (zero hardcoded mm clamp)
                let text_h = crate::tolerance_text_height_world(self.doc);
                if !gdt_rows.is_empty() {
                    let box_h = text_h * 1.95;
                    let ix = tol.insertion_point.x;
                    let iy = tol.insertion_point.y;
                    let local_to_world = |lx: f64, ly: f64| -> [f64; 2] {
                        let gx = ix + lx * cr - ly * sr;
                        let gy = iy + lx * sr + ly * cr;
                        let (wx, wy) = mat.apply(gx, gy);
                        [wx, wy]
                    };
                    for (ri, row) in gdt_rows.iter().enumerate() {
                        let y_top = -(ri as f64) * box_h + 0.5 * box_h;
                        let y_bot = y_top - box_h;
                        let y_mid = 0.5 * (y_top + y_bot);

                        let mut cells: Vec<String> = Vec::with_capacity(2 + row.datums.len());
                        cells.push(row.symbol.clone());
                        let mut tol_str = String::new();
                        if row.diameter_zone {
                            tol_str.push('⌀');
                        }
                        if let Some(v) = row.tolerance_value {
                            let s = format!("{v:.4}");
                            tol_str.push_str(s.trim_end_matches('0').trim_end_matches('.'));
                        } else if !row.raw_tolerance.is_empty() {
                            tol_str.push_str(&row.raw_tolerance);
                        }
                        if let Some(ref mmod) = row.material_modifier {
                            match mmod.as_str() {
                                "MMC" => tol_str.push('Ⓜ'),
                                "LMC" => tol_str.push('Ⓛ'),
                                "RFS" => tol_str.push('Ⓢ'),
                                "P" => tol_str.push('Ⓟ'),
                                _ => {}
                            }
                        }
                        cells.push(tol_str);
                        for d in &row.datums {
                            cells.push(d.clone());
                        }

                        // Compute cell widths: symbol box is square (~box_h), others sized to content
                        let mut xs = Vec::with_capacity(cells.len() + 1);
                        xs.push(0.0f64);
                        for (ci, cell) in cells.iter().enumerate() {
                            let w = if ci == 0 {
                                box_h * 1.05
                            } else {
                                let n = cell.chars().count().max(1) as f64;
                                (n * text_h * 0.72 + text_h * 0.85).max(box_h * 0.95)
                            };
                            let prev = *xs.last().unwrap_or(&0.0);
                            xs.push(prev + w);
                        }
                        let total_w = *xs.last().unwrap_or(&box_h);

                        // Outer rectangle + vertical compartment dividers
                        if !self.text_only {
                            let p0 = local_to_world(0.0, y_bot);
                            let p1 = local_to_world(total_w, y_bot);
                            let p2 = local_to_world(total_w, y_top);
                            let p3 = local_to_world(0.0, y_top);
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: vec![p0, p1, p2, p3],
                                closed: true,
                                style: style_id,
                                width_mul: 0.95,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                clip_id,
                            });
                            let mut dividers = Vec::with_capacity(xs.len());
                            for &vx in xs.iter().skip(1).take(xs.len().saturating_sub(2)) {
                                dividers.push((
                                    local_to_world(vx, y_bot),
                                    local_to_world(vx, y_top),
                                ));
                            }
                            if !dividers.is_empty() {
                                self.primitives.push(RichPrimitive::StrokeSegments(Box::new(crate::rich_ir::StrokeSegmentsData {
                                    segments: dividers,
                                    style: style_id,
                                    width_mul: 0.85,
                                    force_solid: true,
                                    hatch_clip_loops: None,
                                    hatch_tiling: None,
                                    clip_id,
                                })));
                            }
                        }

                        // Render symbol (cell 0) as crisp font-independent vector strokes so rare
                        // Unicode GD&T glyphs like ⌭ (cylindricity) / ⏥ (flatness) / ⌖ (position)
                        // never show tofu missing-glyph boxes, and render text for tolerance/datums.
                        for (ci, cell) in cells.iter().enumerate() {
                            if cell.is_empty() {
                                continue;
                            }
                            let cx = 0.5 * (xs[ci] + xs[ci + 1]);
                            if ci == 0 && !self.text_only {
                                let r = text_h * 0.50;
                                let mut strokes: Vec<Vec<[f64; 2]>> = Vec::new();
                                let mk_circle = |rad: f64, ox: f64, oy: f64| -> Vec<[f64; 2]> {
                                    (0..=16)
                                        .map(|k| {
                                            let a = TAU * (k as f64) / 16.0;
                                            local_to_world(
                                                cx + ox + rad * a.cos(),
                                                y_mid + oy + rad * a.sin(),
                                            )
                                        })
                                        .collect()
                                };
                                match row.characteristic.as_str() {
                                    "cylindricity" => {
                                        strokes.push(mk_circle(r * 0.62, 0.0, 0.0));
                                        strokes.push(vec![
                                            local_to_world(cx - r * 1.05, y_mid - r * 0.85),
                                            local_to_world(cx - r * 0.35, y_mid + r * 0.85),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx + r * 0.35, y_mid - r * 0.85),
                                            local_to_world(cx + r * 1.05, y_mid + r * 0.85),
                                        ]);
                                    }
                                    "circularity" => {
                                        strokes.push(mk_circle(r * 0.78, 0.0, 0.0));
                                    }
                                    "concentricity" => {
                                        strokes.push(mk_circle(r * 0.85, 0.0, 0.0));
                                        strokes.push(mk_circle(r * 0.45, 0.0, 0.0));
                                    }
                                    "position" => {
                                        strokes.push(mk_circle(r * 0.58, 0.0, 0.0));
                                        strokes.push(vec![
                                            local_to_world(cx - r, y_mid),
                                            local_to_world(cx + r, y_mid),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx, y_mid - r),
                                            local_to_world(cx, y_mid + r),
                                        ]);
                                    }
                                    "perpendicularity" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.85, y_mid - r * 0.75),
                                            local_to_world(cx + r * 0.85, y_mid - r * 0.75),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx, y_mid - r * 0.75),
                                            local_to_world(cx, y_mid + r * 0.85),
                                        ]);
                                    }
                                    "parallelism" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.65, y_mid - r * 0.8),
                                            local_to_world(cx - r * 0.15, y_mid + r * 0.8),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx + r * 0.15, y_mid - r * 0.8),
                                            local_to_world(cx + r * 0.65, y_mid + r * 0.8),
                                        ]);
                                    }
                                    "angularity" => {
                                        strokes.push(vec![
                                            local_to_world(cx + r * 0.8, y_mid + r * 0.75),
                                            local_to_world(cx - r * 0.8, y_mid - r * 0.7),
                                            local_to_world(cx + r * 0.85, y_mid - r * 0.7),
                                        ]);
                                    }
                                    "flatness" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.9, y_mid - r * 0.5),
                                            local_to_world(cx + r * 0.4, y_mid - r * 0.5),
                                            local_to_world(cx + r * 0.9, y_mid + r * 0.5),
                                            local_to_world(cx - r * 0.4, y_mid + r * 0.5),
                                            local_to_world(cx - r * 0.9, y_mid - r * 0.5),
                                        ]);
                                    }
                                    "straightness" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.95, y_mid),
                                            local_to_world(cx + r * 0.95, y_mid),
                                        ]);
                                    }
                                    "symmetry" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.55, y_mid + r * 0.55),
                                            local_to_world(cx + r * 0.55, y_mid + r * 0.55),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.9, y_mid),
                                            local_to_world(cx + r * 0.9, y_mid),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.55, y_mid - r * 0.55),
                                            local_to_world(cx + r * 0.55, y_mid - r * 0.55),
                                        ]);
                                    }
                                    "circular_runout" | "total_runout" => {
                                        let is_total = row.characteristic == "total_runout";
                                        let offsets: &[f64] = if is_total { &[-r * 0.35, r * 0.35] } else { &[0.0] };
                                        for &ox in offsets {
                                            strokes.push(vec![
                                                local_to_world(cx + ox - r * 0.45, y_mid - r * 0.75),
                                                local_to_world(cx + ox + r * 0.45, y_mid + r * 0.75),
                                            ]);
                                            strokes.push(vec![
                                                local_to_world(cx + ox + r * 0.05, y_mid + r * 0.65),
                                                local_to_world(cx + ox + r * 0.45, y_mid + r * 0.75),
                                                local_to_world(cx + ox + r * 0.48, y_mid + r * 0.30),
                                            ]);
                                        }
                                        if is_total {
                                            strokes.push(vec![
                                                local_to_world(cx - r * 0.80, y_mid - r * 0.75),
                                                local_to_world(cx + r * 0.00, y_mid - r * 0.75),
                                            ]);
                                        }
                                    }
                                    "profile_of_a_line" | "profile_of_a_surface" => {
                                        let mut arc: Vec<[f64; 2]> = (0..=12)
                                            .map(|k| {
                                                let a = std::f64::consts::PI * (k as f64) / 12.0;
                                                local_to_world(
                                                    cx + r * 0.8 * a.cos(),
                                                    y_mid - r * 0.35 + r * 0.8 * a.sin(),
                                                )
                                            })
                                            .collect();
                                        if row.characteristic == "profile_of_a_surface" {
                                            if let Some(&first) = arc.first() {
                                                arc.push(first);
                                            }
                                        }
                                        strokes.push(arc);
                                    }
                                    _ => {}
                                }
                                if !strokes.is_empty() {
                                    for pts in strokes {
                                        self.primitives.push(RichPrimitive::StrokePolyline {
                                            pts,
                                            closed: false,
                                            style: style_id,
                                            width_mul: 0.90,
                                            constant_width_world: 0.0,
                                            force_solid: true,
                                            explicit_dash_px: None,
                                            clip_id,
                                        });
                                    }
                                    continue;
                                }
                            }
                            let anchor = local_to_world(cx, y_mid);
                            self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                                text: cell.clone(),
                                anchor_world: anchor,
                                height_world: text_h * mat_scale,
                                width_factor: 0.82,
                                rotation_rad: rot,
                                align_x: 0.5,
                                align_y: 0.5,
                                underlined: false,
                                primary_font: String::new(),
                                big_font: String::new(),
                                etype: "TOLERANCE",
                                handle: if ri == 0 && ci == 0 {
                                    handle_hex()
                                } else {
                                    None
                                },
                                is_label: true,
                                label_group: None,
                                group_full_text: None,
                                group_anchor_world: None,
                                style: style_id,
                                clip_id,
                            })));
                        }
                    }
                } else {
                    let txt = self
                        .decode_ctx
                        .strip_mtext(&tol.text, "")
                        .replace("%%v", " | ")
                        .replace("%%V", " | ");
                    if !txt.trim().is_empty() {
                        let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: txt.trim().to_string(),
                            anchor_world: [wx, wy],
                            height_world: text_h * mat_scale,
                            width_factor: 0.85,
                            rotation_rad: rot,
                            align_x: 0.0,
                            align_y: 0.5,
                            underlined: false,
                            primary_font: String::new(),
                            big_font: String::new(),
                            etype: "TOLERANCE",
                            handle: handle_hex(),
                            is_label: true,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: style_id,
                            clip_id,
                        })));
                    }
                }
            }
            EntityType::Point(pt) => {
                let (wx, wy) = mat.apply(pt.location.x, pt.location.y);
                self.primitives.push(RichPrimitive::PointMarker {
                    pos: [wx, wy],
                    style: style_id,
                    clip_id,
                });
            }
            EntityType::Ray(r) => {
                let dlen = r.direction.x.hypot(r.direction.y);
                if dlen > 1e-9 {
                    let span = self.view_span_world;
                    let p0 = mat.apply(r.base_point.x, r.base_point.y);
                    let p1 = mat.apply(
                        r.base_point.x + (r.direction.x / dlen) * span,
                        r.base_point.y + (r.direction.y / dlen) * span,
                    );
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: vec![[p0.0, p0.1], [p1.0, p1.1]],
                        closed: false,
                        style: style_id,
                        width_mul: 0.75,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        clip_id,
                    });
                }
            }
            EntityType::XLine(xl) => {
                let dlen = xl.direction.x.hypot(xl.direction.y);
                if dlen > 1e-9 {
                    let span = self.view_span_world;
                    let ux = xl.direction.x / dlen;
                    let uy = xl.direction.y / dlen;
                    let p0 = mat.apply(xl.base_point.x - ux * span, xl.base_point.y - uy * span);
                    let p1 = mat.apply(xl.base_point.x + ux * span, xl.base_point.y + uy * span);
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: vec![[p0.0, p0.1], [p1.0, p1.1]],
                        closed: false,
                        style: style_id,
                        width_mul: 0.75,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        clip_id,
                    });
                }
            }
            EntityType::Wipeout(w) => {
                let verts = w.world_boundary_vertices();
                if verts.len() >= 3 {
                    let polygon: Vec<[f64; 2]> = verts
                        .iter()
                        .map(|v| {
                            let (wx, wy) = mat.apply(v.x, v.y);
                            [wx, wy]
                        })
                        .collect();
                    self.primitives.push(RichPrimitive::WipeoutMask {
                        polygon,
                        style: style_id,
                        clip_id,
                    });
                }
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                let ins_bp = cad_kernel::block_base_point(self.doc, &ins.block_name);
                let child_clip = if let Some((poly_world, inverted)) = self
                    .xclip_index
                    .world_polygon_for_insert(
                        ins,
                        (ins_bp.x, ins_bp.y),
                        [mat.a, mat.b, mat.c, mat.d, mat.tx, mat.ty],
                    )
                {
                    let id = self.clips.len() as u32;
                    self.clips.push(ClipRegion {
                        polygon_world: poly_world,
                        inverted,
                        parent_clip: clip_id,
                    });
                    Some(id)
                } else {
                    clip_id
                };

                let (se3_cells, _) = cad_kernel::expand_insert_cells_se3(
                    ins,
                    acadrust::types::Vector3::ZERO,
                    None,
                    cad_kernel::MAX_MINSERT_DIM,
                );
                for cell in se3_cells {
                    let ca = cell.mat2d();
                    let sub_mat = mat.mul(&Mat2D {
                        a: ca[0],
                        b: ca[1],
                        c: ca[2],
                        d: ca[3],
                        tx: ca[4],
                        ty: ca[5],
                    });
                    let prev_alpha = self.parent_alpha;
                    self.parent_alpha = alpha_u8;
                    self.visit_block(
                        &ins.block_name,
                        sub_mat,
                        eff_color,
                        &lt_name,
                        &eff_layer,
                        child_clip,
                        cam,
                        depth,
                        stack,
                    );
                    self.parent_alpha = prev_alpha;
                }

                // Attached ATTRIBs are NOT clipped by block XCLIP (matching AutoCAD & render.rs)
                for att in &ins.attributes {
                    if att.flags.invisible {
                        continue;
                    }
                    let underlined = cad_text_has_underline(&att.value);
                    let txt = self.decode_ctx.extract_attrib_text(
                        self.doc,
                        att,
                        self.style_font_name(&att.text_style),
                    );
                    if !txt.is_empty() {
                        let a_layer = if (att.common.layer.is_empty() || att.common.layer == "0")
                            && !eff_layer.is_empty()
                        {
                            eff_layer.as_str()
                        } else {
                            att.common.layer.as_str()
                        };
                        let a_layer_lower = a_layer.to_ascii_lowercase();
                        if !self
                            .layer_states
                            .get(&a_layer_lower)
                            .map(|ls| ls.visible)
                            .unwrap_or(true)
                        {
                            continue;
                        }
                        if !self.vp_frozen_layers.is_empty()
                            && self.vp_frozen_layers.contains(&a_layer_lower)
                        {
                            continue;
                        }
                        if let Some(ref lf) = self.layer_filter {
                            if !lf.contains(&a_layer_lower) {
                                continue;
                            }
                        }
                        let (wf, eff_h) = resolve_style_wf_h(
                            &self.text_styles,
                            &att.text_style,
                            Some(att.width_factor),
                            att.height,
                            0.88,
                        );
                        let v_align = match att.vertical_alignment {
                            AttVAlign::Top => 1.0f32,
                            AttVAlign::Middle => 0.5f32,
                            _ => 0.0f32,
                        };
                        let (align_x, align_y, use_ap) = match att.horizontal_alignment {
                            AttHAlign::Center => (0.5f32, v_align, true),
                            AttHAlign::Middle => (0.5f32, 0.5f32, true),
                            AttHAlign::Right => (1.0f32, v_align, true),
                            _ => (
                                0.0f32,
                                v_align,
                                matches!(att.vertical_alignment, AttVAlign::Top | AttVAlign::Middle),
                            ),
                        };
                        let ap_ok = use_ap
                            && (att.alignment_point.x.abs() > 1e-6
                                || att.alignment_point.y.abs() > 1e-6);
                        let pt = if ap_ok {
                            att.alignment_point
                        } else {
                            att.insertion_point
                        };
                        let (ox, oy) = crate::ocs_to_wcs_xy(att.normal, pt.x, pt.y, pt.z);
                        let a_color = resolve_entity_color(
                            att.common.color,
                            &a_layer_lower,
                            self.layer_states,
                            eff_color,
                        );
                        let a_style = self.styles.intern(StyleEntry {
                            layer_name: a_layer.to_string(),
                            color: a_color,
                            alpha: resolve_entity_alpha(
                                att.common.transparency,
                                &a_layer_lower,
                                self.layer_states,
                                alpha_u8,
                            ),
                            lineweight_mm_x100: None,
                            linetype_name: "continuous".to_string(),
                            linetype_scale_x1000: 1000,
                        });
                        let (wx, wy) = mat.apply(ox, oy);
                        let arot = effective_text_rot(att.rotation, att.normal.z, &mat);
                        let (pf, bf) = self.style_font_pair(&att.text_style);
                        let a_handle = if att.common.handle.is_null() {
                            None
                        } else {
                            Some(format!("{:X}", att.common.handle.value()))
                        };
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: txt,
                            anchor_world: [wx, wy],
                            height_world: eff_h * mat_scale,
                            width_factor: wf,
                            rotation_rad: arot,
                            align_x,
                            align_y,
                            underlined,
                            primary_font: pf,
                            big_font: bf,
                            etype: "ATTRIB",
                            handle: a_handle,
                            is_label: true,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: a_style,
                            clip_id,
                        })));
                    }
                }
            }
            EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_) => {
                let exploded = explode_bridge::explode_acis_or_mline_with_doc(Some(self.doc), e);
                if exploded.is_empty() {
                    self.note_unsupported("3DSOLID");
                } else {
                    self.exploded_fallbacks += 1;
                    for sub in &exploded {
                        for (pts2d, closed) in explode_bridge::project_exploded_entity_2d(sub, cam) {
                            let wpts: Vec<[f64; 2]> = pts2d
                                .into_iter()
                                .map(|p| {
                                    let (wx, wy) = mat.apply(p[0], p[1]);
                                    [wx, wy]
                                })
                                .collect();
                            if wpts.len() >= 2 {
                                self.primitives.push(RichPrimitive::StrokePolyline {
                                    pts: wpts,
                                    closed,
                                    style: style_id,
                                    width_mul: 1.0,
                                    constant_width_world: 0.0,
                                    force_solid: false,
                                    explicit_dash_px: None,
                                    clip_id,
                                });
                            }
                        }
                    }
                }
            }
            EntityType::Viewport(_) => {
                if !self.viewport_rendered {
                    self.note_unsupported("VIEWPORT");
                }
            }
            EntityType::RasterImage(img) => {
                self.emit_raster_image_or_placeholder(img, mat, alpha_u8, &eff_layer, style_id, clip_id);
            }
            EntityType::Ole2Frame(ole) => {
                if !self.emit_ole2frame_fallback(ole, mat, &eff_layer, style_id, clip_id) {
                    self.note_unsupported("OLE2FRAME");
                }
            }
            EntityType::Underlay(ul) => {
                let (u_strokes, u_fills) = super::explode_bridge::compile_underlay_primitives(
                    self.doc,
                    ul,
                    self.parent_path.parent(),
                );
                if u_strokes.is_empty() && u_fills.is_empty() {
                    self.note_unsupported("UNDERLAY");
                } else {
                    for contours in u_fills {
                        let wcontours: Vec<Vec<[f64; 2]>> = contours
                            .into_iter()
                            .map(|ring| {
                                ring.into_iter()
                                    .map(|p| {
                                        let (wx, wy) = mat.apply(p[0], p[1]);
                                        [wx, wy]
                                    })
                                    .collect()
                            })
                            .collect();
                        self.primitives.push(RichPrimitive::FilledContours {
                            contours: wcontours,
                            fill_rule: RichFillRule::EvenOdd,
                            use_fill_palette: true,
                            alpha_override: None,
                            gradient: None,
                            style: style_id,
                            clip_id,
                        });
                    }
                    for (pts, closed) in u_strokes {
                        let wpts: Vec<[f64; 2]> = pts
                            .into_iter()
                            .map(|p| {
                                let (wx, wy) = mat.apply(p[0], p[1]);
                                [wx, wy]
                            })
                            .collect();
                        self.primitives.push(RichPrimitive::StrokePolyline {
                            pts: wpts,
                            closed,
                            style: style_id,
                            width_mul: 1.0,
                            constant_width_world: 0.0,
                            force_solid: true,
                            explicit_dash_px: None,
                            clip_id,
                        });
                    }
                }
            }
            EntityType::Helix(hx) => {
                let eval_pts = crate::eval_spline_2d(&hx.spline);
                if eval_pts.len() >= 2 {
                    let wpts: Vec<[f64; 2]> = eval_pts
                        .into_iter()
                        .map(|(x, y)| {
                            let (wx, wy) = mat.apply(x, y);
                            [wx, wy]
                        })
                        .collect();
                    self.emit_polyline_with_linetype(
                        wpts,
                        false,
                        style_id,
                        &lt_name,
                        c.linetype_scale,
                        1.0,
                        0.0,
                        clip_id,
                    );
                } else {
                    for sub in e.explode().into_iter().take(4096) {
                        self.visit_entity(
                            &sub,
                            mat,
                            eff_color,
                            &lt_name,
                            &eff_layer,
                            clip_id,
                            cam,
                            depth + 1,
                            stack,
                        );
                    }
                }
            }
            EntityType::Shape(shp) => {
                let sz = shp.size.abs().max(1e-4);
                let wf = if shp.relative_x_scale.is_finite() && shp.relative_x_scale > 0.05 {
                    shp.relative_x_scale
                } else {
                    1.0
                };
                let (cr, sr) = (shp.rotation.cos(), shp.rotation.sin());
                let (ox, oy) = crate::ocs_to_wcs_xy(
                    shp.normal,
                    shp.insertion_point.x,
                    shp.insertion_point.y,
                    shp.insertion_point.z,
                );
                let xf_shape = |lx: f64, ly: f64| -> [f64; 2] {
                    let sx = lx * sz * wf;
                    let sy = ly * sz;
                    let (wx, wy) = mat.apply(ox + sx * cr - sy * sr, oy + sx * sr + sy * cr);
                    [wx, wy]
                };
                if let Some(glyph) =
                    super::builtin_shx::decode_builtin_ltype_shape(shp.shape_number.clamp(0, i16::MAX as i32) as i16, 1.0)
                {
                    for poly in glyph.polylines {
                        let pts: Vec<[f64; 2]> = poly.into_iter().map(|(lx, ly)| xf_shape(lx, ly)).collect();
                        if pts.len() >= 2 {
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts,
                                closed: false,
                                style: style_id,
                                width_mul: 1.0,
                                constant_width_world: 0.0,
                                force_solid: false,
                                explicit_dash_px: None,
                                clip_id,
                            });
                        }
                    }
                } else {
                    // Fallback engineering symbol diamond + center mark so SHAPE never renders invisible
                    let diamond = vec![
                        xf_shape(0.0, -0.45),
                        xf_shape(0.45, 0.0),
                        xf_shape(0.0, 0.45),
                        xf_shape(-0.45, 0.0),
                    ];
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: diamond,
                        closed: true,
                        style: style_id,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        clip_id,
                    });
                    if !shp.shape_name.trim().is_empty() {
                        let [wx, wy] = xf_shape(0.0, 0.0);
                        let (pf, bf) = self.style_font_pair(&shp.style_name);
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: shp.shape_name.trim().to_string(),
                            anchor_world: [wx, wy],
                            height_world: (sz * mat_scale * 0.7).max(0.1),
                            width_factor: 0.85,
                            rotation_rad: effective_text_rot(shp.rotation, shp.normal.z, &mat),
                            align_x: 0.5,
                            align_y: 0.5,
                            underlined: false,
                            primary_font: pf,
                            big_font: bf,
                            etype: "SHAPE",
                            handle: handle_hex(),
                            is_label: true,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: style_id,
                            clip_id,
                        })));
                    }
                }
            }
            EntityType::Extended(_) => {
                // For PROXYGRAPHICS=0 TianZheng custom entities, prefer deterministic TArch
                // architectural geometry (double-line walls/columns/openings) before generic
                // proxy placeholders. Entities WITH real AcGi proxy graphics return `false`
                // from `emit_tarch_dxf_fallback` and fall straight into `emit_proxy_fallback`.
                if !self.emit_tarch_dxf_fallback(e, &mat, style_id, clip_id) {
                    self.emit_proxy_fallback(e, mat, &eff_layer, style_id, clip_id);
                }
            }
            EntityType::Unknown(_) => {
                if !self.emit_tarch_dxf_fallback(e, &mat, style_id, clip_id)
                    && !self.emit_proxy_fallback(e, mat, &eff_layer, style_id, clip_id)
                {
                    self.note_unsupported("UNKNOWN");
                }
            }
            _ => {}
        }
    }
}

/// Build a draw-order-sorted, style-aware [`RichSceneIR`] from an already-prepared layout.
pub fn build_rich_scene_ir_prepared<'a>(
    doc: &'a CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'a>,
    opts: &RichBuildOptions,
) -> RichSceneIR {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, Some(parent_path));
    let used_draworder = prepared.sort_index.get(prepared.block_record_handle).is_some();
    let (linetypes, lt_by_handle) = build_linetype_tables(doc);
    let complex_linetypes: HashMap<String, &LineType> = doc
        .line_types
        .iter()
        .filter(|lt| linetype::is_complex_linetype(lt))
        .map(|lt| (lt.name.to_ascii_lowercase(), lt))
        .collect();
    let global_lt_scale = doc.header.linetype_scale.abs().max(1e-4);
    let xref_map: HashMap<String, &'a ResolvedXref> = prepared
        .resolved_xrefs
        .iter()
        .map(|x| (x.block_name.to_ascii_lowercase(), x))
        .collect();
    let shx_reg = if opts.expand_complex_linetypes {
        Some(cached_shx_registry(
            opts.shx_dir
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(Path::new),
        ))
    } else {
        None
    };

    let mut ctx = RichBuildCtx {
        doc,
        decode_ctx,
        parent_path,
        layer_states: &prepared.layer_states,
        sort_index: SortOrderIndex::build(doc),
        text_styles: build_text_style_map(doc),
        text_style_fonts: build_text_style_font_map(doc),
        xref_map,
        xclip_index: crate::scene_ir::build_xclip_index(doc),
        anno_active_scale_name: cad_enablers::document_annotation_scale(doc).name,
        lt_by_handle,
        complex_linetypes,
        merged_linetypes: linetypes,
        shx_reg,
        global_lt_scale,
        vp_lt_scale: 1.0,
        vp_frozen_layers: HashSet::new(),
        vp_layer_overrides: HashMap::new(),
        parent_alpha: 255,
        layer_filter: opts.layer_filter.as_ref().and_then(|s| {
            let norm: HashSet<String> = s
                .iter()
                .map(|l| l.trim().to_ascii_lowercase())
                .filter(|l| !l.is_empty())
                .collect();
            if norm.is_empty() { None } else { Some(norm) }
        }),
        raster_cache: HashMap::new(),
        proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(doc),
        px_per_unit: opts.px_per_unit.max(1e-9),
        view_span_world: opts.view_span_world.max(1e-3),
        subpixel_cull: opts.allow_subpixel_cull && prepared.visible_entities > 60_000,
        mega_guard: opts.allow_mega_guard && prepared.visible_entities > 250_000,
        text_only: opts.text_only,
        expand_complex_linetypes: opts.expand_complex_linetypes,
        generate_hatch_patterns: opts.generate_hatch_patterns,
        decode_rasters: opts.decode_rasters,
        styles: StyleTable::new(),
        clips: Vec::new(),
        primitives: Vec::with_capacity(if opts.text_only {
            prepared.visible_texts.min(4096)
        } else {
            prepared.ordered_ents.len().min(65_536)
        }),
        next_label_group: 0,
        viewport_rendered: false,
        unsupported_count: 0,
        unsupported_kinds: Vec::new(),
        complex_linetype_texts: 0,
        exploded_fallbacks: 0,
        raster_quads: 0,
        nonrect_vpclips: 0,
        depth_truncated_count: 0,
        hatch_segments_total: 0,
        raster_decoded_bytes: 0,
    };

    let mut stack = Vec::with_capacity(16);
    let top_cam = explode_bridge::OrthoCamera3D::top_down();

    // 1. PaperSpace Viewports (ModelSpace rendered through each active VPCLIP + VPFROZEN)
    if !prepared.raw_layout.eq_ignore_ascii_case("Model") && !prepared.ps_viewports.is_empty() {
        let layer_name_by_handle: HashMap<Handle, String> = doc
            .layers
            .iter()
            .map(|ly| (ly.handle, ly.name.clone()))
            .collect();
        let msp_ents: Vec<&EntityType> = doc
            .block_records
            .get("*Model_Space")
            .map(|br| {
                let ordered_h = ctx.sort_index.ordered_handles(br.handle, &br.entity_handles);
                ordered_h
                    .into_iter()
                    .filter_map(|h| doc.get_entity(h))
                    .collect()
            })
            .unwrap_or_default();

        for &vpe in &prepared.ps_viewports {
            let hw = vpe.width * 0.5;
            let hh = vpe.height * 0.5;
            if let Some(cb) = opts.cull_bbox {
                if vpe.center.x + hw < cb[0]
                    || vpe.center.x - hw > cb[2]
                    || vpe.center.y + hh < cb[1]
                    || vpe.center.y - hh > cb[3]
                {
                    continue;
                }
            }
            let clip_id = if let Some(poly) =
                raster_vpclip::extract_viewport_clip_polygon(doc, vpe).filter(|p| p.len() >= 3)
            {
                ctx.nonrect_vpclips += 1;
                let id = ctx.clips.len() as u32;
                ctx.clips.push(ClipRegion {
                    polygon_world: poly,
                    inverted: false,
                    parent_clip: None,
                });
                Some(id)
            } else {
                let id = ctx.clips.len() as u32;
                ctx.clips.push(ClipRegion {
                    polygon_world: vec![
                        [vpe.center.x - hw, vpe.center.y - hh],
                        [vpe.center.x + hw, vpe.center.y - hh],
                        [vpe.center.x + hw, vpe.center.y + hh],
                        [vpe.center.x - hw, vpe.center.y + hh],
                    ],
                    inverted: false,
                    parent_clip: None,
                });
                Some(id)
            };

            ctx.vp_frozen_layers.clear();
            for fh in &vpe.frozen_layers {
                if let Some(lname) = layer_name_by_handle.get(fh) {
                    ctx.vp_frozen_layers.insert(lname.to_ascii_lowercase());
                }
            }
            // Populate per-viewport layer property overrides (`ADSK_XREC_LAYER_*_OVR`) via `acadrust`
            // and per-viewport annotation scale (`ASDK_XREC_ANNOTATION_SCALE_INFO`).
            ctx.vp_layer_overrides.clear();
            let vp_h = vpe.common.handle;
            if !vp_h.is_null() {
                let mut any_ovr = false;
                let mut cloned_layers: Option<HashMap<String, LayerState>> = None;
                for (lname_lower, base_ls) in ctx.layer_states.iter() {
                    if base_ls.handle.is_null() {
                        continue;
                    }
                    let color_ovr = doc
                        .layer_viewport_overrides(
                            base_ls.handle,
                            acadrust::objects::KnownXRecordKind::LayerViewportColorOverride,
                        )
                        .into_iter()
                        .find(|(h, _)| *h == vp_h)
                        .and_then(|(_, v)| v.as_i32());
                    let alpha_ovr = doc
                        .layer_viewport_overrides(
                            base_ls.handle,
                            acadrust::objects::KnownXRecordKind::LayerViewportAlphaOverride,
                        )
                        .into_iter()
                        .find(|(h, _)| *h == vp_h)
                        .and_then(|(_, v)| v.as_i32());
                    let lw_ovr = doc
                        .layer_viewport_overrides(
                            base_ls.handle,
                            acadrust::objects::KnownXRecordKind::LayerViewportLineweightOverride,
                        )
                        .into_iter()
                        .find(|(h, _)| *h == vp_h)
                        .and_then(|(_, v)| v.as_i32());
                    let lt_ovr = doc
                        .layer_viewport_overrides(
                            base_ls.handle,
                            acadrust::objects::KnownXRecordKind::LayerViewportLinetypeOverride,
                        )
                        .into_iter()
                        .find(|(h, _)| *h == vp_h)
                        .and_then(|(_, v)| v.as_handle())
                        .and_then(|lth| ctx.lt_by_handle.get(&lth).cloned());
                    if color_ovr.is_some() || alpha_ovr.is_some() || lw_ovr.is_some() || lt_ovr.is_some() {
                        any_ovr = true;
                        let map = cloned_layers.get_or_insert_with(|| ctx.layer_states.clone());
                        if let Some(entry) = map.get_mut(lname_lower) {
                            if let Some(cv) = color_ovr {
                                match Color::from_true_color_value(cv) {
                                    Color::Rgb { r, g, b } => entry.true_color = Some((r, g, b)),
                                    other => {
                                        if let Some(idx) = other.index() {
                                            entry.true_color = None;
                                            entry.aci = idx;
                                        }
                                    }
                                }
                            }
                            if let Some(av) = alpha_ovr {
                                if let acadrust::types::Transparency::Explicit(val) =
                                    acadrust::types::Transparency::from_alpha_value(av as u32)
                                {
                                    entry.transparency_alpha = 255u8.saturating_sub(val).max(16);
                                }
                            }
                            if let Some(lwv) = lw_ovr {
                                if let Some(mm) = LineWeight::from_value(lwv as i16)
                                    .millimeters()
                                    .filter(|&v| v > 0.0)
                                {
                                    entry.lineweight_mm = Some(mm);
                                }
                            }
                            if let Some(lt_name) = lt_ovr {
                                entry.linetype = lt_name;
                            }
                        }
                    }
                }
                if any_ovr {
                    if let Some(map) = cloned_layers {
                        ctx.vp_layer_overrides = map;
                    }
                }
            }
            let old_anno_scale = ctx.anno_active_scale_name.clone();
            if !vp_h.is_null() {
                if let Some(sc_h) = doc.viewport_annotation_scale(vp_h) {
                    if let Some(acadrust::objects::ObjectType::Scale(sc)) = doc.objects.get(&sc_h) {
                        if !sc.name.trim().is_empty() {
                            ctx.anno_active_scale_name = sc.name.clone();
                        }
                    }
                }
            }
            let vp_mat = viewport_model_to_paper_mat(vpe);
            let vp_cam = explode_bridge::OrthoCamera3D::from_viewport(vpe);
            let old_subpixel = ctx.subpixel_cull;
            let old_mega = ctx.mega_guard;
            let old_vp_lt_scale = ctx.vp_lt_scale;
            ctx.vp_lt_scale = if doc.header.paper_space_linetype_scaling {
                1.0
            } else {
                vp_mat.scale_est().max(1e-4)
            };
            ctx.subpixel_cull = opts.allow_subpixel_cull && msp_ents.len() > 60_000;
            ctx.mega_guard = opts.allow_mega_guard && msp_ents.len() > 250_000;
            let before = ctx.primitives.len();
            for &me in &msp_ents {
                ctx.visit_entity(
                    me,
                    vp_mat,
                    ResolvedColor::Aci(7),
                    "continuous",
                    "",
                    clip_id,
                    &vp_cam,
                    0,
                    &mut stack,
                );
            }
            if ctx.primitives.len() > before {
                ctx.viewport_rendered = true;
            }
            ctx.subpixel_cull = old_subpixel;
            ctx.mega_guard = old_mega;
            ctx.vp_lt_scale = old_vp_lt_scale;
            ctx.anno_active_scale_name = old_anno_scale;
            ctx.vp_layer_overrides.clear();
            ctx.vp_frozen_layers.clear();
        }
    }

    // 2. Top-level layout entities (in SORTENTSTABLE draw order, with viewport & subpixel culling)
    let do_rot = prepared.ucs_deg.abs() > 1.0;
    let rad = -prepared.ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    for &e in &prepared.ordered_ents {
        if !entity_is_visible(e, &prepared.layer_states) {
            continue;
        }
        if opts.cull_bbox.is_some() || ctx.subpixel_cull {
            if let Some(eb) = entity_bbox_rotated_indexed(
                doc,
                e,
                &prepared.blk_bboxes,
                Some(&prepared.xclip_index),
                cos_a,
                sin_a,
                do_rot,
            ) {
                if let Some(cb) = opts.cull_bbox {
                    if eb.2 < cb[0] || eb.0 > cb[2] || eb.3 < cb[1] || eb.1 > cb[3] {
                        continue;
                    }
                }
                if ctx.subpixel_cull
                    && !matches!(
                        e,
                        EntityType::Text(_)
                            | EntityType::MText(_)
                            | EntityType::AttributeEntity(_)
                            | EntityType::Tolerance(_)
                            | EntityType::Table(_)
                            | EntityType::Dimension(_)
                            | EntityType::MultiLeader(_)
                            | EntityType::Point(_)
                            | EntityType::Ray(_)
                            | EntityType::XLine(_)
                    )
                    && (eb.2 - eb.0) * opts.px_per_unit < 0.35
                    && (eb.3 - eb.1) * opts.px_per_unit < 0.35
                {
                    continue;
                }
            }
        }
        ctx.visit_entity(
            e,
            Mat2D::identity(),
            ResolvedColor::Aci(7),
            "continuous",
            "",
            None,
            &top_cam,
            0,
            &mut stack,
        );
    }

    RichSceneIR {
        raw_layout: prepared.raw_layout.clone(),
        active_layout: prepared.decoded_layout.clone(),
        ucs_deg: prepared.ucs_deg,
        styles: ctx.styles,
        clips: ctx.clips,
        linetypes: ctx.merged_linetypes,
        paper_space_linetype_scaling: doc.header.paper_space_linetype_scaling,
        measurement_metric: doc.header.measurement != 0
            || matches!(doc.header.insertion_units, 4 | 5 | 6 | 7 | 13 | 14),
        primitives: ctx.primitives,
        visible_entities: prepared.visible_entities,
        visible_texts: prepared.visible_texts,
        has_image: prepared.has_image,
        has_underlay: prepared.has_underlay,
        viewport_rendered: ctx.viewport_rendered,
        unsupported_count: ctx.unsupported_count,
        unsupported_kinds: ctx.unsupported_kinds,
        used_draworder,
        complex_linetype_texts: ctx.complex_linetype_texts,
        exploded_fallbacks: ctx.exploded_fallbacks,
        raster_quads: ctx.raster_quads,
        nonrect_vpclips: ctx.nonrect_vpclips,
        depth_truncated_count: ctx.depth_truncated_count,
    }
}

/// Convenience one-shot builder (preserves M1 signature for unit tests & direct callers).
pub fn build_rich_scene_ir(
    doc: &CadDocument,
    parent_path: &Path,
    layout_arg: &str,
    auto_rotate: bool,
    shx_reg: Option<&crate::shx_font::ShxFontRegistry>,
) -> Result<RichSceneIR, String> {
    let _ = shx_reg;
    let prepared = PreparedLayout::prepare(doc, parent_path, layout_arg, auto_rotate, false)?;
    let opts = RichBuildOptions::default();
    Ok(build_rich_scene_ir_prepared(doc, parent_path, &prepared, &opts))
}
