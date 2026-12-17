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
    build_var_width_quads, fit_table_cell_lines,
    generate_hatch_pattern_segments, MergedTableLayout,
};
use crate::render::{
    build_linetype_tables, build_text_style_font_map, cached_shx_registry,
    effective_text_rot, is_renderable_ps_viewport,
    Mat2D,
};
use crate::{
    build_layer_states, build_text_style_map, cad_text_has_underline, compute_block_bboxes,
    compute_block_bboxes_with_xclip,
    detect_ucs_deg, entity_bbox_rotated_indexed, entity_is_visible,
    expand_insert_boxes_for_smart_bbox, insert_xclip_box_wcs, is_finite_box,
    resolve_active_layout, resolve_style_wf_h, resolve_table_cell_text,
    rot_xy, text_anchor_ocs, LayerState, SmartBBoxResult,
};
use crate::geometry_core::{
    compute_smart_bbox_unrounded_with_kinds, compute_smart_bbox_with_stats_and_kinds,
    is_text_like_entity,
};
use acadrust::entities::attribute_definition::{
    HorizontalAlignment as AttHAlign, VerticalAlignment as AttVAlign,
};
use crate::transform::Mat4;
use acadrust::entities::hatch::HatchStyleType;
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
        Self::prepare_for_block(
            doc,
            path,
            raw_layout,
            br_h,
            ents,
            layer_states,
            auto_rotate,
            need_bbox,
        )
    }

    /// Prepare an explicitly chosen layout block (used by multi-layout `pdf --layout all`).
    ///
    /// When the current request has loaded this host (same path string), XREF dependencies
    /// are tracked from the `scene_host_path` form, as in scene construction, and the request
    /// identity is recorded (an identity already recorded for the request wins). Otherwise
    /// XREFs resolve from `path` without tracking, so no child file is hashed.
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
    ) -> Result<Self, String> {
        let sort_index = SortOrderIndex::build(doc);
        let ucs_deg = if auto_rotate {
            detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
        } else {
            0.0
        };
        let ordered_ents = sort_index.entity_view(block_record_handle, ents.into()).into_owned();
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        let (cos_a, sin_a) = (rad.cos(), rad.sin());
        let xclip_index = crate::scene_ir::build_xclip_index(doc);
        let blk_bboxes = compute_block_bboxes_with_xclip(doc, &layer_states, Some(&xclip_index));
        let key = path.to_string_lossy();
        let resolved_xrefs = if let Some(version) = crate::doc_loader::request_host_version(&key) {
            let host = crate::scene_ir::scene_host_path(path);
            let policy = crate::fidelity_ext::current_xref_sandbox_policy(&host);
            let mut deps = crate::fidelity_ext::XrefDependencies::default();
            let resolved = crate::fidelity_ext::resolve_xrefs_tracked(
                doc,
                &host,
                crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
                &policy,
                Some(&mut deps),
                None,
            );
            crate::doc_loader::derive_request_identity(&key, version, &deps, &policy, &host)?;
            resolved
        } else {
            resolve_xrefs_rs(doc, path, 4)
        };
        let xref_map: HashMap<String, &ResolvedXref> = resolved_xrefs
            .iter()
            .map(|x| (x.block_name.to_ascii_lowercase(), x))
            .collect();

        let mut visible_entities = 0usize;
        let mut visible_texts = 0usize;
        let mut boxes = Vec::new();
        let mut box_is_text = Vec::new();
        let mut ps_viewports: Vec<&'a acadrust::entities::Viewport> = Vec::new();
        let mut has_image = false;
        let mut has_underlay = false;

        let anno_scale = cad_enablers::document_annotation_scale(doc).name;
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
            let Some(anno) = crate::scene_ir::evaluate_entity_annotative_mat2d(doc, e, &anno_scale) else {
                continue;
            };
            visible_entities += 1;
            match e {
                EntityType::Text(_) | EntityType::MText(_) => visible_texts += 1,
                EntityType::RasterImage(_) => has_image = true,
                EntityType::Underlay(_) => has_underlay = true,
                _ => {}
            }
            if need_bbox {
                let eb_opt = crate::geometry_core::annotated_entity_bbox(
                    doc, e, &blk_bboxes, &xclip_index, &anno, cos_a, sin_a, do_rot,
                );
                let mut pushed_xref = false;
                if let Some(ins) = cad_kernel::as_insert(e) {
                    let tiny_or_none = eb_opt
                        .map(|b| (b.2 - b.0).abs() < 1e-6 && (b.3 - b.1).abs() < 1e-6)
                        .unwrap_or(true);
                    if tiny_or_none && xref_map.contains_key(&ins.block_name.to_ascii_lowercase()) {
                        let mut xboxes = Vec::new();
                        collect_xref_insert_boxes(
                            doc,
                            ins,
                            &xref_map,
                            Mat2D::identity(),
                            cos_a,
                            sin_a,
                            do_rot,
                            0,
                            &mut xboxes,
                        );
                        if !xboxes.is_empty() {
                            box_is_text.resize(box_is_text.len() + xboxes.len(), false);
                            boxes.extend(xboxes);
                            pushed_xref = true;
                        }
                    }
                }
                if !pushed_xref {
                    if let Some(eb) = eb_opt {
                        boxes.push(eb);
                        box_is_text.push(is_text_like_entity(e));
                    }
                }
            }
        }

        let is_ps = !raw_layout.eq_ignore_ascii_case("Model");
        if need_bbox {
            append_ps_viewport_boxes(is_ps, &ps_viewports, &mut boxes, &mut box_is_text);
            if visible_entities <= 4 {
                expand_sparse_inserts_into_boxes(
                    doc,
                    &ordered_ents,
                    &layer_states,
                    &xclip_index,
                    cos_a,
                    sin_a,
                    do_rot,
                    &blk_bboxes,
                    &mut boxes,
                    &mut box_is_text,
                );
            }
        }

        let smart_bbox = if need_bbox {
            let mut sb_opt = compute_smart_bbox_unrounded_with_kinds(&boxes, Some(&box_is_text));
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

        Ok(Self {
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
        })
    }

    /// Return the framed target bbox matching `render_file_with_options` (2.5% padding or explicit override).
    /// Returns `None` when neither an explicit `bbox_override` nor a non-empty layout `smart_bbox` exists.
    pub fn framed_bbox(&self, bbox_override: Option<(f64, f64, f64, f64)>) -> Option<(f64, f64, f64, f64)> {
        if let Some(b) = bbox_override {
            Some((b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3)))
        } else {
            self.smart_bbox.map(crate::render::overview_frame)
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
    box_is_text: &mut Vec<bool>,
) {
    if is_ps {
        for vpe in ps_viewports {
            boxes.push(viewport_box_2d(vpe));
            box_is_text.push(false);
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
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    boxes: &mut Vec<(f64, f64, f64, f64)>,
    box_is_text: &mut Vec<bool>,
) {
    let mut expanded = Vec::new();
    let mut replaced = Vec::new();
    let scale = cad_enablers::document_annotation_scale(doc).name;
    for &e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        if let Some(ins) = cad_kernel::as_insert(e) {
            if !crate::scene_ir::evaluate_entity_annotative_mat2d(doc, e, &scale)
                .is_some_and(|mat| mat.is_identity()) {
                continue;
            }
            if insert_xclip_box_wcs(doc, Some(xclip_index), ins).is_none() {
                let before = expanded.len();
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
                if expanded.len() > before {
                    replaced.extend(entity_bbox_rotated_indexed(
                        doc, e, blk_bboxes, Some(xclip_index), cos_a, sin_a, do_rot,
                    ));
                }
            }
        }
    }
    if expanded.len() >= 12 {
        // Replace only expanded inserts. Keep native entities and clipped/xref boxes.
        for bound in replaced {
            if let Some(pos) = boxes.iter().position(|b| *b == bound) {
                boxes.remove(pos);
                if pos < box_is_text.len() {
                    box_is_text.remove(pos);
                }
            }
        }
        box_is_text.resize(box_is_text.len() + expanded.len(), false);
        boxes.extend(expanded);
    }
}

/// Sample OCS bulge polyline vertices `(x, y, bulge)` into transformed 2D world coordinates.
fn sample_ocs_bulge_world(
    verts: impl ExactSizeIterator<Item = ([f64; 2], f64)>,
    closed: bool,
    normal: acadrust::types::Vector3,
    elevation: f64,
    px_scale: f64,
    world: &Mat4,
) -> Vec<[f64; 2]> {
    let mut points = Vec::with_capacity(verts.len() + 8);
    let axes = world.mul(&Mat4::from_ocs_arbitrary_axis(normal));
    crate::curves::visit_placed_bulge_poly(
        verts, closed, &axes,
        |theta, r| ((r * theta * px_scale / 3.0).ceil() as usize).clamp(4, 48),
        |[x, y]| {
            points.push(axes.apply_xyz_xy(x, y, elevation).into());
        },
    );
    points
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
    box_is_text: &mut Vec<bool>,
) -> Option<SmartBBoxResult> {
    let resolved_xrefs = resolve_xrefs_rs(doc, path, 4);
    let xref_map: HashMap<String, &ResolvedXref> = resolved_xrefs
        .iter()
        .map(|x| (x.block_name.to_ascii_lowercase(), x))
        .collect();
    let is_ps = !raw_layout.eq_ignore_ascii_case("Model");
    let mut ps_viewports: Vec<&'a acadrust::entities::Viewport> = Vec::new();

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
                        collect_xref_insert_boxes(
                            doc,
                            ins,
                            &xref_map,
                            Mat2D::identity(),
                            cos_a,
                            sin_a,
                            do_rot,
                            0,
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
                                    if pos < box_is_text.len() {
                                        box_is_text.swap_remove(pos);
                                    }
                                }
                            }
                            box_is_text.resize(box_is_text.len() + xboxes.len(), false);
                            boxes.extend(xboxes);
                        }
                    }
                }
            }
        }
    }
    append_ps_viewport_boxes(is_ps, &ps_viewports, boxes, box_is_text);
    if visible_entities <= 4 {
        expand_sparse_inserts_into_boxes(
            doc,
            ents,
            layer_states,
            xclip_index,
            cos_a,
            sin_a,
            do_rot,
            blk_bboxes,
            boxes,
            box_is_text,
        );
    }

    let mut res_opt = compute_smart_bbox_with_stats_and_kinds(boxes, Some(box_is_text));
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
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    // Resolved XREFs already have a canonical file cycle guard.
    // Each level uses a different document's block names.
    if crate::check_block_expand(depth, &ins.block_name, &[]) != crate::BlockExpandGuard::Allow {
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
    let Some(model) = xref.doc.block_records.get("*Model_Space") else {
        return;
    };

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

        for xe in model.entity_handles.iter().filter_map(|h| xref.doc.get_entity(*h)) {
            if !entity_is_visible(xe, &xref.layer_states) {
                continue;
            }
            if let Some(sub_ins) = cad_kernel::as_insert(xe) {
                if child_xref_map.contains_key(&sub_ins.block_name.to_ascii_lowercase()) {
                    let before = out.len();
                    collect_xref_insert_boxes(
                        &xref.doc,
                        sub_ins,
                        &child_xref_map,
                        eff_mat,
                        cos_a,
                        sin_a,
                        do_rot,
                        depth + 1,
                        out,
                    );
                    if out.len() > before {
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
    let raw = if th.is_finite() && th.abs() > 1e-12 {
        th.abs() * scale_est
    } else {
        match bbox_h {
            Some(bh) if bh.is_finite() && bh > 1e-12 => bh * 0.15,
            _ => 0.0,
        }
    };
    match bbox_h {
        Some(bh) if bh.is_finite() && bh > 1e-12 => raw.min(bh * 0.25),
        _ => raw,
    }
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
    curves: crate::curve_cache::CurveCache,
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
    layout_font: Option<&'a crate::lazy_font::LazyFont>,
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
    origins: super::Origins,
    track_origins: bool,
    origin_path: usize,
    trace_path: Vec<String>,
    next_label_group: u32,
    viewport_rendered: bool,
    unsupported_count: usize,
    unsupported_kinds: Vec<&'static str>,
    complex_linetype_texts: usize,
    exploded_fallbacks: usize,
    raster_quads: usize,
    nonrect_vpclips: usize,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
    /// Cumulative non-solid HATCH pattern segments emitted across the entire sheet (OOM cap).
    hatch_segments_total: usize,
    /// Cumulative decoded raster RGBA bytes cached in `raster_cache` (OOM cap).
    raster_decoded_bytes: usize,
}

impl<'a> RichBuildCtx<'a> {
    fn skipped(&self, handle: u64, kind: &str, reason: &str) {
        crate::cad_trace!("render.skip", "path"=>self.trace_path,
            "handle"=>format!("{handle:X}"), "type"=>kind, "reason"=>reason);
    }

    fn skip_entity(&self, e: &EntityType, reason: &str) {
        self.skipped(e.common().handle.value(), crate::dxftype_name(e), reason);
    }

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
        use crate::protocol::decode_single_tarch_dxf_entity;
        let Some(dec) = decode_single_tarch_dxf_entity(e) else {
            return false;
        };
        let Some(shape) = dec.outline() else {
            self.skip_entity(e, "missing_custom_geometry");
            return false;
        };
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: shape.points.into_iter().map(|[x,y]| mat.apply(x,y).into()).collect(),
            closed: shape.closed, style: style_id, width_mul: shape.width_mul,
            constant_width_world: 0., force_solid: false, explicit_dash_px: None, clip_id,
        });
        true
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
        mat: &Mat4,
        parent_color: ResolvedColor,
        parent_lt: &str,
        parent_layer: &str,
        clip_id: Option<u32>,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        let skip_block = |reason: &str| {
            crate::cad_trace!("render.block_skip", "path"=>self.trace_path, "reason"=>reason);
        };
        match crate::check_block_expand(depth, bname, stack) {
            crate::BlockExpandGuard::Allow => {}
            crate::BlockExpandGuard::DepthExceeded => {
                self.depth_truncated_count += 1;
                return skip_block("block_depth");
            }
            crate::BlockExpandGuard::CycleDetected => {
                self.cycle_refs_count += 1;
                return skip_block("block_cycle");
            }
            crate::BlockExpandGuard::EmptyName => return skip_block("empty_block_name"),
        }
        let br_opt = self.doc.block_records.get(bname);
        let base = br_opt.map_or(acadrust::Vector3::ZERO, |br| br.base_point);
        let eff_mat = mat.mul(&Mat4::translation(-base.x, -base.y, -base.z));
        let is_xref_or_empty = br_opt
            .map(|br| br.flags.is_xref || br.flags.is_xref_overlay || br.entity_handles.is_empty())
            .unwrap_or(true);
        if is_xref_or_empty {
            if let Some(xref) = self.xref_map.get(&bname.to_ascii_lowercase()).copied() {
                let ib = xref.doc.header.model_space_insertion_base;
                let eff_mat = eff_mat.mul(&Mat4::translation(-ib.x, -ib.y, -ib.z));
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
                let old_path = std::mem::replace(&mut self.parent_path, &xref.resolved_path);
                let prefix = format!("{}|", xref.block_name.to_ascii_lowercase());
                let old_frozen = std::mem::take(&mut self.vp_frozen_layers);
                self.vp_frozen_layers = old_frozen.iter().filter_map(|s|
                    s.strip_prefix(&prefix).map(str::to_owned)).collect();
                let old_overrides = std::mem::take(&mut self.vp_layer_overrides);
                if !old_overrides.is_empty() {
                    self.vp_layer_overrides = xref.layer_states.clone();
                    for (key, value) in &old_overrides {
                        if let Some(child) = key.strip_prefix(&prefix) {
                            self.vp_layer_overrides.insert(child.to_owned(), value.clone());
                        }
                    }
                }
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

                if let Some(mbr) = xref.doc.block_records.get("*Model_Space") {
                    let mut child_stack = Vec::new();
                    let ordered = self.sort_index.handle_view(mbr.handle, &mbr.entity_handles);
                    for &h in ordered.iter() {
                        if let Some(xe) = xref.doc.get_entity(h) {
                            self.visit_entity(
                                xe,
                                &eff_mat,
                                parent_color,
                                parent_lt,
                                parent_layer,
                                clip_id,
                                depth + 1,
                                &mut child_stack,
                            );
                        } else {
                            self.skipped(h.value(), "UNKNOWN", "missing_block_child");
                        }
                    }
                } else {
                    skip_block("missing_xref_model_space");
                }

                self.doc = old_doc;
                self.parent_path = old_path;
                self.vp_frozen_layers = old_frozen;
                self.vp_layer_overrides = old_overrides;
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
            return skip_block("unresolved_block");
        };
        if br.entity_handles.is_empty() {
            return skip_block(if br.flags.is_xref || br.flags.is_xref_overlay {
                "unresolved_xref"
            } else {
                "empty_block"
            });
        }
        let ordered = self.sort_index.handle_view(br.handle, &br.entity_handles);
        stack.push(bname.to_string());
        for &h in ordered.iter() {
            if let Some(be) = self.doc.get_entity(h) {
                self.visit_entity(
                    be,
                    &eff_mat,
                    parent_color,
                    parent_lt,
                    parent_layer,
                    clip_id,
                    depth + 1,
                    stack,
                );
            } else {
                self.skipped(h.value(), "UNKNOWN", "missing_block_child");
            }
        }
        stack.pop();
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_entity(
        &mut self,
        e: &EntityType,
        mat: &Mat4,
        parent_color: ResolvedColor,
        parent_lt: &str,
        parent_layer: &str,
        clip_id: Option<u32>,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        let start = self.primitives.len();
        let n = self.origins.ranges.len();
        self.emit_entity(e, mat, parent_color, parent_lt, parent_layer, clip_id, depth, stack);
        let end = self.primitives.len();
        crate::cad_trace!("render.visit", "handle"=>format!("{:X}", e.common().handle.value()),
            "type"=>crate::dxftype_name(e), "path"=>self.trace_path, "primitives"=>end-start);
        // Never attribute nested emissions or synthetic null handles to their container.
        if self.track_origins && start < end && n == self.origins.ranges.len() && !cad_kernel::is_insert(e)
            && !e.common().handle.is_null()
        {
            self.origins.ranges.push((start..end, e.common().handle.value(), self.origin_path));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_entity(
        &mut self,
        e: &EntityType,
        mat: &Mat4,
        parent_color: ResolvedColor,
        parent_lt: &str,
        parent_layer: &str,
        clip_id: Option<u32>,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        if depth > crate::MAX_BLOCK_DEPTH {
            self.depth_truncated_count += 1;
            return self.skip_entity(e, "block_depth");
        }
        let c = e.common();
        if c.invisible {
            return self.skip_entity(e, "entity_hidden");
        }
        let eff_layer = cad_kernel::effective_child_layer(&c.layer, parent_layer, depth);
        let eff_layer_lower = eff_layer.to_ascii_lowercase();
        if !self
            .layer_states
            .get(&eff_layer_lower)
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return self.skip_entity(e, "layer_hidden");
        }
        if !self.vp_frozen_layers.is_empty() && self.vp_frozen_layers.contains(&eff_layer_lower) {
            return self.skip_entity(e, "viewport_frozen");
        }
        if let Some(ref lf) = self.layer_filter {
            if !cad_kernel::is_insert(e) && !lf.contains(&eff_layer_lower) {
                return self.skip_entity(e, "layer_filter");
            }
        }

        // Annotative scale visibility & full 2D affine placement override (shift + rotation + scale)
        // shared with `scene_ir` & `inspect`.
        let Some(anno_mat) = crate::scene_ir::evaluate_entity_annotative_mat2d(
            self.doc,
            e,
            self.anno_active_scale_name.as_str(),
        ) else {
            return self.skip_entity(e, "annotation_scale");
        };
        let world = if anno_mat.is_identity() { *mat } else { mat.mul(&anno_mat.embedded()) };
        let [a, b, yx, d, tx, ty] = world.to_affine2d();
        let mat = Mat2D { a, b, c: yx, d, tx, ty };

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
            return self.skip_entity(e, "text_only");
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
            eff_layer,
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
                let p0 = world.apply_xyz_xy(l.start.x, l.start.y, l.start.z);
                let p1 = world.apply_xyz_xy(l.end.x, l.end.y, l.end.z);
                if self.subpixel_cull
                    && (p1.0 - p0.0).abs() * self.px_per_unit < 0.3
                    && (p1.1 - p0.1).abs() * self.px_per_unit < 0.3
                {
                    return self.skip_entity(e, "subpixel");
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
                    return self.skip_entity(e, "insufficient_polyline_geometry");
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
                            let (wx, wy) = world.apply_ocs_xy(lp.normal, v.location.x, v.location.y, lp.elevation);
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
                let world_pts = sample_ocs_bulge_world(
                    lp.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                    lp.is_closed,
                    lp.normal,
                    lp.elevation,
                    px_scale,
                    &world,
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
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                }
                let closed = p.flags.is_closed();
                let wpts = sample_ocs_bulge_world(
                    p.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                    closed,
                    p.normal,
                    p.elevation,
                    px_scale,
                    &world,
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
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                }
                let wpts: Vec<[f64; 2]> = p
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) = world.apply_xyz_xy(v.position.x, v.position.y, v.position.z);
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
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                }
                let wpts: Vec<[f64; 2]> = p
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) = world.apply_xyz_xy(v.location.x, v.location.y, v.location.z);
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
                    return self.skip_entity(e, "subpixel");
                }
                let Some(arc) = world.project_circle(ci.center, ci.radius, ci.normal, 0., TAU) else {
                    self.note_unsupported("CIRCLE");
                    return self.skip_entity(e, "invalid_conic");
                };
                let sx = arc.u.0.hypot(arc.u.1);
                let sy = arc.v.0.hypot(arc.v.1);
                let scale_ref = sx.max(sy);
                let dot = arc.u.0 * arc.v.0 + arc.u.1 * arc.v.1;
                let uniform_scale = (sx - sy).abs() <= 1e-6 * scale_ref
                    && dot.abs() <= 1e-6 * scale_ref * scale_ref;
                let is_complex_lt = self.expand_complex_linetypes
                    && self
                        .complex_linetypes
                        .get(&lt_name.to_ascii_lowercase())
                        .map(|lt| linetype::is_complex_linetype(lt))
                        .unwrap_or(false);
                if uniform_scale && !is_complex_lt {
                    self.primitives.push(RichPrimitive::Circle {
                        center: arc.center.into(),
                        radius: sx,
                        style: style_id,
                        width_mul: 1.0,
                        force_solid: false,
                        clip_id,
                    });
                } else {
                    let steps = ((r_px * TAU / 3.0).ceil() as usize).clamp(12, 72);
                    let pts = self.curves.samples(arc, steps, false);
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
                let Some(arc) = world.project_circle(ar.center, ar.radius, ar.normal, ar.start_angle, ar.end_angle) else {
                    self.note_unsupported("ARC");
                    return self.skip_entity(e, "invalid_conic");
                };
                let arc_px = ar.radius.abs() * arc.sweep * px_scale;
                if self.subpixel_cull && arc_px < 0.3 {
                    return self.skip_entity(e, "subpixel");
                }
                let steps = ((arc_px / 3.0).ceil() as usize).clamp(6, 64);
                let pts = self.curves.samples(arc, steps, true);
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
                let Some(arc) = world.project_ellipse(el) else {
                    return self.skip_entity(e, "invalid_conic");
                };
                let radius = arc.u.0.hypot(arc.u.1).max(arc.v.0.hypot(arc.v.1));
                let steps = ((radius * arc.sweep * self.px_per_unit / 3.0).ceil() as usize).clamp(12, 72);
                let pts = self.curves.samples(arc, steps, !arc.full());
                self.emit_polyline_with_linetype(
                    pts,
                    arc.full(),
                    style_id,
                    &lt_name,
                    c.linetype_scale,
                    1.0,
                    0.0,
                    clip_id,
                );
            }
            EntityType::Spline(sp) => {
                if let Ok(parts) = self.curves.splines().display_parts(sp, |p| world.transform_point(p)) {
                    for points in parts {
                        if points.len() >= 2 {
                            let wpts: Vec<[f64; 2]> =
                                points.into_iter().map(|p| [p.x, p.y]).collect();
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
                }
            }
            EntityType::MLine(ml) => {
                let exploded = explode_bridge::explode_acis_or_mline_with_doc(Some(self.doc), e);
                if !exploded.is_empty() {
                    for sub in &exploded {
                        self.visit_entity(
                            sub,
                            &world,
                            eff_color,
                            &lt_name,
                            eff_layer,
                            clip_id,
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
                let corners = [so.first_corner, so.second_corner, so.fourth_corner, so.third_corner];
                let ring = corners.into_iter().map(|p| world.apply_ocs_xy(so.normal, p.x, p.y, p.z).into()).collect();
                self.primitives.push(RichPrimitive::FilledContours {
                    contours: vec![ring],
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
                    return self.skip_entity(e, "hatch_path_limit");
                }
                let polydisplay = if h.is_mpolygon {
                    self.doc
                        .drawing_variable("POLYDISPLAY")
                        .and_then(|v| v.trim().parse::<i32>().ok())
                } else {
                    None
                };
                let plane = crate::hatch_plane(h, &world);
                let mut loops = crate::hatch_boundary_loops(&h.paths, &plane, 2048);
                loops.retain(|ring| ring.len() >= 3);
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
                        for pts in crate::hatch_boundary_loops(&h.mpolygon_invalid_loops, &plane, 512) {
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
                    if h.style != HatchStyleType::Normal && loops.len() > 1 {
                        loops = crate::scene_ir::hatch_fill_paths(
                            loops.into_iter().map(std::borrow::Cow::Owned).collect(), h.style,
                        );
                        if loops.is_empty() {
                            return self.skip_entity(e, "empty_hatch_fill");
                        }
                    }
                    let fill_rule = if h.style == HatchStyleType::Ignore {
                        RichFillRule::Winding
                    } else {
                        RichFillRule::EvenOdd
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
                                    let w0 = plane.apply_xy(0., 0.);
                                    let w1 = plane.apply_xy(h.gradient_color.angle.cos(), h.gradient_color.angle.sin());
                                    let world_ang = (w1.1 - w0.1).atan2(w1.0 - w0.0);
                                    gradient_meta = Some(GradientFillMeta {
                                        color0: gc0,
                                        color1: gc1,
                                        angle_rad: world_ang,
                                    });
                                }
                                self.styles.intern(StyleEntry {
                                    layer_name: eff_layer.to_owned(),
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
                                    layer_name: eff_layer.to_owned(),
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
                                    let wb = plane.apply_xy(bx, by);
                                    let wd = plane.apply_xy(bx + dx, by + dy);
                                    let wo = plane.apply_xy(bx + pl.offset.x, by + pl.offset.y);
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
                            if let Some(segments) = generate_hatch_pattern_segments(
                                h,
                                loops.iter().flatten().fold(
                                    (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
                                    |(a,b,c,d), &[x,y]| (a.min(x), b.min(y), c.max(x), d.max(y)),
                                ),
                                self.px_per_unit,
                                rem_hatch_segs,
                                &world,
                            ) {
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
                    // DXF LEADER group 10/20/30 vertices are WCS (consistent with scene_ir.rs).
                    let wpts: Vec<[f64; 2]> = ld
                        .vertices
                        .iter()
                        .map(|v| {
                            let (wx, wy) = mat.apply(v.x, v.y);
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
                        &world,
                        eff_color,
                        &lt_name,
                        eff_layer,
                        clip_id,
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
                                &world,
                                eff_color,
                                &lt_name,
                                eff_layer,
                                clip_id,
                                depth + 1,
                                stack,
                            );
                        }
                    } else {
                        let eff = crate::effective_dim(self.doc, d, mat_scale);
                        let shown = eff.shown_text;
                        if !shown.is_empty() {
                            if let Some((mw_x, mw_y)) = crate::dimension_text_middle_wcs(base) {
                                let (wx, wy) = mat.apply(mw_x, mw_y);
                                let trot = effective_text_rot(base.text_rotation, base.normal.z, &mat);
                                let dim_h = if self.doc.header.text_height.is_finite()
                                    && self.doc.header.text_height > 1e-12
                                {
                                    self.doc.header.text_height
                                } else {
                                    let m = d.measurement().abs();
                                    if m.is_finite() && m > 1e-12 {
                                        m * 0.06
                                    } else {
                                        0.0
                                    }
                                };
                                if dim_h > 1e-12 {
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
                    let p = tb.insertion_point;
                    let tmat = world.mul(&Mat4::translation(p.x, p.y, p.z));
                    let prev_alpha = self.parent_alpha;
                    self.parent_alpha = alpha_u8;
                    self.visit_block(
                        &tb.block_name,
                        &tmat,
                        eff_color,
                        &lt_name,
                        eff_layer,
                        clip_id,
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
                                let cw = (rx1 - rx0).abs().max(1e-9);
                                let rh = (ry_top - ry_bot).abs().max(1e-9);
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
                let raw = field_txt.as_deref().unwrap_or(&m.value);
                let (base_wf, base_h) =
                    resolve_style_wf_h(&self.text_styles, &m.style, None, m.height, 0.78);
                let decoded = self.decode_ctx.decode_mtext_spans(raw, &sfont);
                let layout = super::text_layout::layout(m, &decoded, base_h, base_wf, self.layout_font);
                if layout.incomplete {
                    self.note_unsupported("MTEXT_RUN_LIMIT");
                    return self.skip_entity(e, "mtext_run_limit");
                }
                let rotation = m.dwg_x_direction
                    .filter(|dir| dir.x.abs() + dir.y.abs() > 1e-12)
                    .map_or(m.rotation, |dir| dir.y.atan2(dir.x));
                let (sr, cr) = rotation.sin_cos();
                let mrot = effective_text_rot(rotation, m.normal.z, &mat);
                let (pf, bf) = self.style_font_pair(&m.style);
                let grp = (layout.runs.len() > 1).then(|| {
                    self.next_label_group = self.next_label_group.wrapping_add(1);
                    self.next_label_group
                });
                let mut full_text = grp.map(|_| crate::decode_ctx::DocDecodeCtx::plain_mtext(&decoded));
                let orig_anchor = mat.apply(m.insertion_point.x, m.insertion_point.y);
                for (i, run) in layout.runs.into_iter().enumerate() {
                    let style = if let Some(color) = run.color() {
                        let color = resolve_entity_color(color, &eff_layer_lower, eff_layer_states, parent_color);
                        self.styles.intern_ref(eff_layer, color, alpha_u8, lw_mm_x100, "continuous", 1000)
                    } else {
                        style_id
                    };
                    let (wx, wy) = mat.apply(
                        m.insertion_point.x + run.x * cr - run.y * sr,
                        m.insertion_point.y + run.x * sr + run.y * cr,
                    );
                    let primary_font = run.properties.font.as_ref()
                        .map(|f| &f.name).filter(|s| !s.is_empty()).unwrap_or(&pf).clone();
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                        text: run.text,
                        anchor_world: [wx, wy],
                        height_world: run.height * mat_scale,
                        width_factor: run.width,
                        rotation_rad: mrot,
                        align_x: 0.0,
                        align_y: 0.0,
                        underlined: run.properties.underline(),
                        primary_font,
                        big_font: bf.clone(),
                        etype: "MTEXT",
                        handle: handle_hex(),
                        is_label: true,
                        label_group: grp,
                        group_full_text: full_text.take(),
                        group_anchor_world: (i == 0 && grp.is_some()).then_some([orig_anchor.0, orig_anchor.1]),
                        style,
                        clip_id,
                    })));
                }
            }
            EntityType::AttributeEntity(att) => {
                if att.flags.invisible {
                    return self.skip_entity(e, "attribute_hidden");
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
                let is_const_inst = depth > 0;
                let raw_val = match crate::scene_ir::attdef_value(attdef, is_const_inst) {
                    Ok(value) => value,
                    Err(reason) => return self.skip_entity(e, reason),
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
                if txt.is_empty() {
                    return self.skip_entity(e, "empty_text");
                }
                {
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
                    let polygon = crate::scene_ir::project_mask(&world, &verts);
                    self.primitives.push(RichPrimitive::WipeoutMask {
                        polygon,
                        style: style_id,
                        clip_id,
                    });
                } else {
                    self.skip_entity(e, "invalid_mask_boundary");
                }
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                let clip_base = self.xclip_index.get(ins)
                    .map(|_| cad_kernel::block_base_point(self.doc, &ins.block_name));

                let (se3_cells, truncated) = cad_kernel::expand_insert_cells_se3(
                    ins,
                    acadrust::types::Vector3::ZERO,
                    None,
                    cad_kernel::MAX_MINSERT_DIM,
                );
                if truncated {
                    self.skip_entity(e, "array_limit");
                }
                let tracing = crate::cad_trace::is_enabled();
                let attr_cell = se3_cells.first().filter(|_| tracing && !ins.attributes.is_empty())
                    .map(|cell| cell.instance_key(ins));
                for cell in se3_cells {
                    let sub_mat = world.mul(&cell.mat4);
                    let child_clip = if let Some((clip, base)) = clip_base
                        .and_then(|base| self.xclip_index.get(ins).map(|clip| (clip, base)))
                    {
                        let id = self.clips.len() as u32;
                        self.clips.push(ClipRegion {
                            polygon_world: clip.placed(|x, y| sub_mat.apply_xyz_xy(x - base.x, y - base.y, -base.z)),
                            inverted: clip.inverted,
                            parent_clip: clip_id,
                        });
                        Some(id)
                    } else {
                        clip_id
                    };
                    let prev_alpha = self.parent_alpha;
                    self.parent_alpha = alpha_u8;
                    let parent = self.origin_path;
                    if tracing {
                        self.trace_path.push(cell.instance_key(ins));
                    }
                    if self.track_origins {
                        self.origins.paths.push((parent, ins.block_name.clone(), cell.instance_key(ins)));
                        self.origin_path = self.origins.paths.len();
                    }
                    self.visit_block(
                        &ins.block_name,
                        &sub_mat,
                        eff_color,
                        &lt_name,
                        eff_layer,
                        child_clip,
                        depth,
                        stack,
                    );
                    self.parent_alpha = prev_alpha;
                    self.origin_path = parent;
                    if tracing {
                        self.trace_path.pop();
                    }
                }

                // Attached ATTRIBs are NOT clipped by block XCLIP (matching AutoCAD & render.rs)
                let trace_attr = attr_cell.is_some();
                if let Some(cell) = attr_cell {
                    self.trace_path.push(cell);
                }
                for att in &ins.attributes {
                    let skip = |reason| self.skipped(att.common.handle.value(), "ATTRIB", reason);
                    if att.flags.invisible || att.common.invisible {
                        skip("attribute_hidden");
                        continue;
                    }
                    let underlined = cad_text_has_underline(&att.value);
                    let txt = self.decode_ctx.extract_attrib_text(
                        self.doc,
                        att,
                        self.style_font_name(&att.text_style),
                    );
                    if !txt.is_empty() {
                        let a_layer = cad_kernel::effective_child_layer(&att.common.layer, eff_layer, depth + 1);
                        let a_layer_lower = a_layer.to_ascii_lowercase();
                        if !self
                            .layer_states
                            .get(&a_layer_lower)
                            .map(|ls| ls.visible)
                            .unwrap_or(true)
                        {
                            skip("layer_hidden");
                            continue;
                        }
                        if !self.vp_frozen_layers.is_empty()
                            && self.vp_frozen_layers.contains(&a_layer_lower)
                        {
                            skip("viewport_frozen");
                            continue;
                        }
                        if let Some(ref lf) = self.layer_filter {
                            if !lf.contains(&a_layer_lower) {
                                skip("layer_filter");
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
                    } else {
                        skip("empty_text");
                    }
                }
                if trace_attr {
                    self.trace_path.pop();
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
                    let camera = explode_bridge::OrthoCamera3D::from_linear_transform(&world);
                    for sub in &exploded {
                        for (mut wpts, closed) in explode_bridge::project_exploded_entity_2d(sub, &camera) {
                            for p in &mut wpts {
                                p[0] += mat.tx;
                                p[1] += mat.ty;
                            }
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
                self.emit_raster_image_or_placeholder(img, mat, alpha_u8, eff_layer, style_id, clip_id);
            }
            EntityType::Ole2Frame(ole) => {
                if !self.emit_ole2frame_fallback(ole, mat, eff_layer, style_id, clip_id) {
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
                    self.skip_entity(e, "no_underlay_primitives");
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
                let mut emitted_any = false;
                if let Ok(trace) = crate::curves::trace_spline(&hx.spline, |p| {
                    let (wx, wy) = mat.apply(p.x, p.y);
                    acadrust::Vector3::new(wx, wy, p.z)
                }) {
                    for part in trace.parts {
                        if part.points.len() >= 2 {
                            emitted_any = true;
                            let wpts: Vec<[f64; 2]> =
                                part.points.into_iter().map(|p| [p.x, p.y]).collect();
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
                }
                if !emitted_any {
                    for sub in e.explode().into_iter().take(4096) {
                        self.visit_entity(
                            &sub,
                            &world,
                            eff_color,
                            &lt_name,
                            eff_layer,
                            clip_id,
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
                // Resolve SHAPE via the actual SHX shape font referenced by its text style;
                // never guess an unrelated built-in ltypeshp glyph for positive shape numbers.
                // When the SHX file or glyph is missing, draw a placeholder diamond + shape name
                // label AND record `note_unsupported("SHAPE")` so render reports degradation (#5.19).
                let (pf, bf) = self.style_font_pair(&shp.style_name);
                let resolved_shx_glyph = self.shx_reg.as_ref().and_then(|reg| {
                    let font = reg
                        .get(&pf)
                        .or_else(|| reg.get(&shp.style_name))
                        .or_else(|| if !bf.is_empty() { reg.get(&bf) } else { None })?;
                    let code = if shp.shape_number > 0 && shp.shape_number <= u16::MAX as i32 {
                        Some(shp.shape_number as u16)
                    } else if !shp.shape_name.trim().is_empty() {
                        font.code_by_name(shp.shape_name.trim())
                    } else {
                        None
                    }?;
                    font.decode_glyph(code, 1.0, 1.0)
                });
                if let Some(glyph) = resolved_shx_glyph {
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
                    self.note_unsupported("SHAPE");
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
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: shp.shape_name.trim().to_string(),
                            anchor_world: [wx, wy],
                            height_world: (sz * mat_scale * 0.7).max(1e-9),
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
                    self.emit_proxy_fallback(e, mat, eff_layer, style_id, clip_id);
                }
            }
            EntityType::Unknown(_) => {
                if !self.emit_tarch_dxf_fallback(e, &mat, style_id, clip_id)
                    && !self.emit_proxy_fallback(e, mat, eff_layer, style_id, clip_id)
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
    let font = crate::render::load_font(None);
    normalize_layout(doc, parent_path, prepared, opts, font.as_deref(), true)
}

pub(crate) fn build_rich_scene_ir_prepared_with_font<'a>(
    doc: &'a CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'a>,
    opts: &RichBuildOptions,
    layout_font: Option<&'a crate::lazy_font::LazyFont>,
) -> RichSceneIR {
    // Direct paint/export consumers never build the canonical index.
    normalize_layout(doc, parent_path, prepared, opts, layout_font, false)
}

fn normalize_layout<'a>(
    doc: &'a CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'a>,
    opts: &RichBuildOptions,
    layout_font: Option<&'a crate::lazy_font::LazyFont>,
    track_origins: bool,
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
        curves: Default::default(),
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
        layout_font,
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
        origins: Default::default(),
        track_origins,
        origin_path: 0,
        trace_path: Vec::new(),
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
        cycle_refs_count: 0,
        hatch_segments_total: 0,
        raster_decoded_bytes: 0,
    };

    let mut stack = Vec::with_capacity(16);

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
                ctx.sort_index.handle_view(br.handle, &br.entity_handles)
                    .iter()
                    .filter_map(|&h| doc.get_entity(h))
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
            let vp_mat = crate::scene_ir::viewport_placement(vpe);
            let old_subpixel = ctx.subpixel_cull;
            let old_mega = ctx.mega_guard;
            let old_vp_lt_scale = ctx.vp_lt_scale;
            ctx.vp_lt_scale = if doc.header.paper_space_linetype_scaling {
                1.0
            } else {
                vp_mat.linear_scale_est().max(1e-4)
            };
            ctx.subpixel_cull = opts.allow_subpixel_cull && msp_ents.len() > 60_000;
            ctx.mega_guard = opts.allow_mega_guard && msp_ents.len() > 250_000;
            let before = ctx.primitives.len();
            for &me in &msp_ents {
                ctx.visit_entity(
                    me,
                    &vp_mat,
                    ResolvedColor::Aci(7),
                    "continuous",
                    "",
                    clip_id,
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
            ctx.skip_entity(e, if e.common().invisible { "entity_hidden" } else { "layer_hidden" });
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
                        ctx.skip_entity(e, "outside_window");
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
                    ctx.skip_entity(e, "subpixel");
                    continue;
                }
            }
        }
        ctx.visit_entity(
            e,
            &Mat4::IDENTITY,
            ResolvedColor::Aci(7),
            "continuous",
            "",
            None,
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
        origins: ctx.origins,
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
        cycle_refs_count: ctx.cycle_refs_count,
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
