//! Grounded pixel-box label exporter (`export_labels_json_rs`) and
//! pure-Rust vector SVG exporter (`export_svg_rs`).
//!
//! Zero new dependencies: reuses `crate::render`, `crate::hatch_table`,
//! `crate::fidelity_ext`, `crate::ctb`, and `crate` framing/text helpers so
//! pixel projections match `render_file_ex` bit-for-bit.

use crate::ctb::parse_ctb_file;
use crate::fidelity_ext::{
    collect_mesh_wireframe_edges, extract_proxy_fallback, resolve_xrefs_rs, ResolvedXref,
};
use crate::hatch_table::{
    build_var_width_quads, extract_mtext_inline_aci, fit_table_cell_lines,
    generate_hatch_pattern_segments, MergedTableLayout,
};
use crate::render::{
    append_bulge_arc, build_linetype_tables, build_text_style_font_map, cached_shx_registry,
    effective_text_rot, elems_to_dash_vec, is_renderable_ps_viewport, load_cached_doc, load_font,
    name_fallback_dash_px, transparency_to_alpha_u8, viewport_model_to_paper_mat,
    wrap_mtext_lines, Mat2D, PaletteLut, ThemeMode,
};
use fontdue::{Font, Metrics};
use std::sync::Arc;
use crate::{
    build_layer_states, build_text_style_map, cad_text_has_underline, compute_block_bboxes,
    compute_smart_bbox_rs, decode_cad_text_rs, decode_cad_text_with_font_rs, detect_ucs_deg,
    entity_bbox_rotated, entity_bbox_rotated_indexed, entity_is_visible, eval_spline_2d,
    expand_insert_boxes_for_smart_bbox, format_dim_override_text, is_finite_box, ocs_xy,
    parse_mtext_leading_hw, resolve_active_layout, resolve_field_object_text,
    resolve_insert_xclip_wcs_indexed, resolve_style_wf_h, resolve_table_cell_text, rot_xy,
    strip_mtext_formatting, strip_mtext_formatting_with_font, text_anchor_ocs, LayerState,
    XClipMap,
};
use acadrust::entities::attribute_definition::{
    HorizontalAlignment as AttHAlign, VerticalAlignment as AttVAlign,
};
use acadrust::entities::hatch::{BoundaryEdge, HatchStyleType};
use acadrust::entities::mtext::AttachmentPoint;
use acadrust::entities::text::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::{CadDocument, EntityType, Handle, LineWeight};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::fmt::Write as FmtWrite;
use std::fs;
use std::path::Path;

// ---------------------------------------------------------------------------
// Public Output Types
// ---------------------------------------------------------------------------

/// A single CAD annotation projected into rendered image pixel coordinates.
#[derive(Serialize, Clone, Debug)]
pub struct PixelLabelItem {
    pub text: String,
    pub etype: String,
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub world_xy: [f64; 2],
    pub pixel_bbox: [f64; 4], // [px0, py0, px1, py1] clamped inside [0..w, 0..h]
    pub norm_bbox: [f64; 4],  // [u0, v0, u1, v1] in [0..1]
    pub height_px: f64,
}

/// Outcome returned by [`export_labels_json_rs`].
#[derive(Serialize, Clone, Debug)]
pub struct LabelsExportOutcome {
    pub ok: bool,
    pub out_json_path: String,
    pub image_width: u32,
    pub image_height: u32,
    pub cad_bbox: [f64; 4],
    pub label_count: usize,
    pub labels: Vec<PixelLabelItem>,
}

/// Outcome returned by [`export_svg_rs`].
#[derive(Serialize, Clone, Debug)]
pub struct SvgExportOutcome {
    pub ok: bool,
    pub out_path: String,
    pub layout: String,
    pub width: u32,
    pub height: u32,
    pub size_kb: f64,
    pub elements_written: usize,
    pub text_elements: usize,
    pub bbox: [f64; 4],
}

#[derive(Serialize)]
struct LabelsJsonPayload<'a> {
    ok: bool,
    image_width: u32,
    image_height: u32,
    cad_bbox: [f64; 4],
    label_count: usize,
    labels: &'a [PixelLabelItem],
}

// ---------------------------------------------------------------------------
// Exact Viewport Projection (1:1 match with `render::Viewport`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct SvgViewport {
    xmin: f64,
    ymin: f64,
    xmax: f64,
    ymax: f64,
    scale: f64,
    ox: f64,
    oy: f64,
    width: u32,
    height: u32,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
}

impl SvgViewport {
    /// Identical margin, aspect, scale, and offset math as `render::Viewport::new`.
    fn new(bbox: (f64, f64, f64, f64), max_px: u32, ucs_deg: f64) -> Self {
        let bw = (bbox.2 - bbox.0).max(1e-6);
        let bh = (bbox.3 - bbox.1).max(1e-6);
        let max_px = max_px.clamp(8, 4096);
        let min_dim = (max_px.min(8)) as f64;
        let margin = if max_px >= 64 {
            ((max_px as f64) * 0.025).clamp(4.0, 28.0)
        } else {
            0.0
        };
        let aspect = bw / bh;
        let (w, h) = if aspect >= 1.0 {
            (
                max_px,
                ((max_px as f64) / aspect)
                    .round()
                    .clamp(min_dim, max_px as f64) as u32,
            )
        } else {
            (
                ((max_px as f64) * aspect)
                    .round()
                    .clamp(min_dim, max_px as f64) as u32,
                max_px,
            )
        };
        let avail_w = ((w as f64) - 2.0 * margin).max(1.0);
        let avail_h = ((h as f64) - 2.0 * margin).max(1.0);
        let scale = (avail_w / bw).min(avail_h / bh);
        let ox = margin + 0.5 * (avail_w - bw * scale);
        let oy = margin + 0.5 * (avail_h - bh * scale);
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        Self {
            xmin: bbox.0,
            ymin: bbox.1,
            xmax: bbox.2,
            ymax: bbox.3,
            scale,
            ox,
            oy,
            width: w,
            height: h,
            do_rot,
            cos_a: rad.cos(),
            sin_a: rad.sin(),
        }
    }

    /// Reconstruct exact `Viewport` parameters from a previously rendered image's `(width, height, bbox)`.
    fn from_rendered(rendered_bbox: [f64; 4], width: u32, height: u32, ucs_deg: f64) -> Self {
        let xmin = rendered_bbox[0].min(rendered_bbox[2]);
        let ymin = rendered_bbox[1].min(rendered_bbox[3]);
        let xmax = rendered_bbox[0].max(rendered_bbox[2]);
        let ymax = rendered_bbox[1].max(rendered_bbox[3]);
        let bw = (xmax - xmin).max(1e-6);
        let bh = (ymax - ymin).max(1e-6);
        let max_px = width.max(height).clamp(8, 4096);
        let margin = if max_px >= 64 {
            ((max_px as f64) * 0.025).clamp(4.0, 28.0)
        } else {
            0.0
        };
        let avail_w = ((width as f64) - 2.0 * margin).max(1.0);
        let avail_h = ((height as f64) - 2.0 * margin).max(1.0);
        let scale = (avail_w / bw).min(avail_h / bh);
        let ox = margin + 0.5 * (avail_w - bw * scale);
        let oy = margin + 0.5 * (avail_h - bh * scale);
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        Self {
            xmin,
            ymin,
            xmax,
            ymax,
            scale,
            ox,
            oy,
            width,
            height,
            do_rot,
            cos_a: rad.cos(),
            sin_a: rad.sin(),
        }
    }

    #[inline]
    fn world_to_rotated(&self, wx: f64, wy: f64) -> (f64, f64) {
        if self.do_rot {
            rot_xy(wx, wy, self.cos_a, self.sin_a)
        } else {
            (wx, wy)
        }
    }

    #[inline]
    fn to_px(&self, wx: f64, wy: f64) -> (f64, f64) {
        let (rx, ry) = self.world_to_rotated(wx, wy);
        let px = (self.ox + (rx - self.xmin) * self.scale).clamp(-100_000.0, 100_000.0);
        let py = (self.oy + (self.ymax - ry) * self.scale).clamp(-100_000.0, 100_000.0);
        (px, py)
    }

    #[inline]
    fn box_intersects(&self, b: (f64, f64, f64, f64)) -> bool {
        !(b.2 < self.xmin || b.0 > self.xmax || b.3 < self.ymin || b.1 > self.ymax)
    }

    #[inline]
    fn ucs_rad(&self) -> f64 {
        if self.do_rot {
            -self.sin_a.atan2(self.cos_a)
        } else {
            0.0
        }
    }
}

// ---------------------------------------------------------------------------
// XML / Formatting Helpers
// ---------------------------------------------------------------------------

/// Escapes XML 1.0 special characters and strips invalid control characters.
pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => out.push(c),
        }
    }
    out
}

#[inline]
fn fmt_coord(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let r = (v * 100.0).round() / 100.0;
    if (r - r.round()).abs() < 1e-6 {
        format!("{}", r.round() as i64)
    } else {
        let s = format!("{:.2}", r);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[inline]
fn fmt_hex(rgb: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2)
}

fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create output directory {}: {e}", parent.display()))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Smart Framing & XREF BBox Helpers (matches `render_file_ex`)
// ---------------------------------------------------------------------------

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
    if depth >= 8 || stack.iter().any(|s| s == &ins.block_name) {
        return;
    }
    let Some(xref) = xref_map.get(&ins.block_name.to_ascii_lowercase()).copied() else {
        return;
    };
    let br_opt = parent_doc.block_records.get(&ins.block_name);
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let cols = (ins.column_count.max(1) as usize).min(crate::MAX_MINSERT_GRID);
    let rows = (ins.row_count.max(1) as usize).min(crate::MAX_MINSERT_GRID);
    let cr = ins.rotation.cos();
    let sr = ins.rotation.sin();
    let eff_sx = mir * ins.x_scale();
    let eff_rot = mir * ins.rotation;

    let child_xref_map: HashMap<String, &ResolvedXref> = xref
        .children
        .iter()
        .map(|c| (c.block_name.to_ascii_lowercase(), c))
        .collect();
    let xref_blk_bboxes = compute_block_bboxes(&xref.doc, &xref.layer_states);
    let parent_xclip = XClipMap::from_doc(parent_doc);
    let xclip_box = if depth == 0 {
        resolve_insert_xclip_wcs_indexed(parent_doc, &parent_xclip, ins)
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

    let row_idxs: Vec<usize> = if rows > 1 { vec![0, rows - 1] } else { vec![0] };
    let col_idxs: Vec<usize> = if cols > 1 { vec![0, cols - 1] } else { vec![0] };

    stack.push(ins.block_name.clone());
    for &r in &row_idxs {
        for &c in &col_idxs {
            let gx = (c as f64) * ins.column_spacing;
            let gy = (r as f64) * ins.row_spacing;
            let ox = mir * (ins.insert_point.x + gx * cr - gy * sr);
            let oy = ins.insert_point.y + gx * sr + gy * cr;
            let sub_mat = parent_mat.mul(&Mat2D::from_insert(ox, oy, eff_sx, ins.y_scale(), eff_rot));
            let eff_mat = if let Some(br) = br_opt {
                if br.base_point.x.abs() > 1e-9 || br.base_point.y.abs() > 1e-9 {
                    sub_mat.mul(&Mat2D::from_insert(-br.base_point.x, -br.base_point.y, 1.0, 1.0, 0.0))
                } else {
                    sub_mat
                }
            } else {
                sub_mat
            };

            for &xe in &msp_ents {
                if !entity_is_visible(xe, &xref.layer_states) {
                    continue;
                }
                if let EntityType::Insert(sub_ins) = xe {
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
                if let Some((bx0, by0, bx1, by1)) =
                    entity_bbox_rotated(&xref.doc, xe, &xref_blk_bboxes, 1.0, 0.0, false)
                {
                    let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                    let mut xmin = f64::INFINITY;
                    let mut ymin = f64::INFINITY;
                    let mut xmax = f64::NEG_INFINITY;
                    let mut ymax = f64::NEG_INFINITY;
                    for (cx, cy) in corners {
                        let (wx, wy) = eff_mat.apply(cx, cy);
                        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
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
                                let (rx, ry) = if do_rot { rot_xy(px, py, cos_a, sin_a) } else { (px, py) };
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
    stack.pop();
}

#[allow(clippy::too_many_arguments)]
fn compute_framed_bbox(
    doc: &CadDocument,
    raw_layout: &str,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_map: &XClipMap,
    xref_map: &HashMap<String, &ResolvedXref>,
    ps_viewports: &[&acadrust::entities::Viewport],
    vis_count: usize,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    bbox_override: Option<(f64, f64, f64, f64)>,
) -> (f64, f64, f64, f64) {
    if let Some(b) = bbox_override {
        return (b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3));
    }
    let mut boxes = Vec::new();
    let mut xref_boxes_all = Vec::new();
    for &e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        let eb_opt =
            entity_bbox_rotated_indexed(doc, e, blk_bboxes, Some(xclip_map), cos_a, sin_a, do_rot);
        let mut pushed_xref = false;
        if let EntityType::Insert(ins) = e {
            let tiny_or_none = eb_opt
                .map(|b| (b.2 - b.0).abs() < 1e-6 && (b.3 - b.1).abs() < 1e-6)
                .unwrap_or(true);
            if tiny_or_none && xref_map.contains_key(&ins.block_name.to_ascii_lowercase()) {
                let mut xboxes = Vec::new();
                let mut xstack = Vec::new();
                collect_xref_insert_boxes(
                    doc,
                    ins,
                    xref_map,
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
    if !raw_layout.eq_ignore_ascii_case("Model") && !ps_viewports.is_empty() {
        for vpe in ps_viewports {
            let hw = vpe.width * 0.5;
            let hh = vpe.height * 0.5;
            boxes.push((
                vpe.center.x - hw,
                vpe.center.y - hh,
                vpe.center.x + hw,
                vpe.center.y + hh,
            ));
        }
    }
    if vis_count <= 4 {
        let mut expanded = Vec::new();
        for &e in ents {
            if !entity_is_visible(e, layer_states) {
                continue;
            }
            if let EntityType::Insert(ins) = e {
                if resolve_insert_xclip_wcs_indexed(doc, xclip_map, ins).is_none() {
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
            boxes = expanded;
            boxes.extend(xref_boxes_all);
        }
    }
    if let Some(sb) = compute_smart_bbox_rs(&boxes) {
        let max_dim = sb.width.max(sb.height).max(1e-9);
        let px = (sb.width * 0.025).max(max_dim * 0.005);
        let py = (sb.height * 0.025).max(max_dim * 0.005);
        (sb.xmin - px, sb.ymin - py, sb.xmax + px, sb.ymax + py)
    } else {
        (0.0, 0.0, 100.0, 100.0)
    }
}

// ---------------------------------------------------------------------------
// 1. Grounded Pixel-Box Label Exporter (1:1 `render.rs` fontdue/SHX metrics)
// ---------------------------------------------------------------------------

struct LabelCollectCtx<'a> {
    doc: &'a CadDocument,
    layer_states: &'a HashMap<String, LayerState>,
    text_styles: HashMap<String, (f64, f64)>,
    text_style_fonts: HashMap<String, (String, String)>,
    xclip_map: XClipMap,
    shx_registry: Arc<crate::shx_font::ShxFontRegistry>,
    font: Option<Arc<Font>>,
    glyph_metrics_cache: HashMap<(char, u16), Metrics>,
    xref_map: HashMap<String, &'a ResolvedXref>,
    vp: &'a SvgViewport,
    clip_rect_px: Option<(f64, f64, f64, f64)>,
    vp_frozen_layers: HashSet<String>,
    out: Vec<PixelLabelItem>,
}

impl<'a> LabelCollectCtx<'a> {
    #[inline]
    fn style_font_name<'s>(&'s self, style_name: &str) -> &'s str {
        self.text_style_fonts
            .get(&style_name.to_ascii_lowercase())
            .map(|(ff, _)| ff.as_str())
            .unwrap_or("")
    }

    #[inline]
    fn effective_layer<'s>(&self, raw_layer: &'s str, parent_layer: &'s str) -> &'s str {
        if raw_layer == "0" && !parent_layer.is_empty() {
            parent_layer
        } else {
            raw_layer
        }
    }
    /// Measure exact rendered screen-pixel bounding box `(sx0, sy0, sx1, sy1)` for a single
    /// line of text matching `RenderCtx::draw_text_with_style` + `draw_text_styled_u` 1:1.
    #[allow(clippy::too_many_arguments)]
    fn measure_line_screen_bbox(
        &mut self,
        style_name: Option<&str>,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        width_factor: f64,
        align_x: f32,
        align_y: f32,
    ) -> Option<(f64, f64, f64, f64)> {
        if text.is_empty() {
            return None;
        }
        let h_abs = height_world.abs();
        if let Some(sname) = style_name {
            let shx_pair = self
                .text_style_fonts
                .get(&sname.to_ascii_lowercase())
                .map(|(p, b)| (p.as_str(), b.as_str()));
            if let Some((primary_shx, bigfont_shx)) = shx_pair {
                if !primary_shx.is_empty() || !bigfont_shx.is_empty() {
                    if let Some((polylines, total_w)) = self.shx_registry.layout_shx_text(
                        text,
                        primary_shx,
                        bigfont_shx,
                        h_abs,
                        width_factor,
                    ) {
                        if h_abs * self.vp.scale < 1.5 {
                            return None;
                        }
                        let dx = -total_w * (align_x as f64);
                        let dy = -h_abs * (align_y as f64);
                        let cr = rot_rad.cos();
                        let sr = rot_rad.sin();
                        let mut sx0 = f64::INFINITY;
                        let mut sy0 = f64::INFINITY;
                        let mut sx1 = f64::NEG_INFINITY;
                        let mut sy1 = f64::NEG_INFINITY;
                        for poly in &polylines {
                            for &(lx, ly) in poly {
                                let rx = lx + dx;
                                let ry = ly + dy;
                                let (px, py) =
                                    self.vp.to_px(wx + rx * cr - ry * sr, wy + rx * sr + ry * cr);
                                if px.is_finite() && py.is_finite() {
                                    sx0 = sx0.min(px);
                                    sy0 = sy0.min(py);
                                    sx1 = sx1.max(px);
                                    sy1 = sy1.max(py);
                                }
                            }
                        }
                        if !sx0.is_finite() {
                            for (lx, ly) in [
                                (dx, dy),
                                (dx + total_w, dy),
                                (dx + total_w, dy + h_abs),
                                (dx, dy + h_abs),
                            ] {
                                let (px, py) =
                                    self.vp.to_px(wx + lx * cr - ly * sr, wy + lx * sr + ly * cr);
                                if px.is_finite() && py.is_finite() {
                                    sx0 = sx0.min(px);
                                    sy0 = sy0.min(py);
                                    sx1 = sx1.max(px);
                                    sy1 = sy1.max(py);
                                }
                            }
                        }
                        if sx0.is_finite() && sy0.is_finite() {
                            return Some((sx0 - 1.0, sy0 - 1.0, sx1 + 1.0, sy1 + 1.0));
                        }
                        return None;
                    }
                }
            }
        }

        let font = Arc::clone(self.font.as_ref()?);
        let px_h = (h_abs * self.vp.scale * 1.28) as f32;
        if px_h < 1.5 {
            return None;
        }
        let px_h = px_h.clamp(3.0, 112.0);
        let quant_h = (px_h.round() as u16).clamp(3, 112);
        let wf = (width_factor as f32).clamp(0.35, 1.8);
        let (base_x_f64, base_y_f64) = self.vp.to_px(wx, wy);
        if !base_x_f64.is_finite() || !base_y_f64.is_finite() {
            return None;
        }
        let base_x = base_x_f64 as f32;
        let base_y = base_y_f64 as f32;

        let ucs_rad = self.vp.ucs_rad();
        let eff_rot = -(rot_rad - ucs_rad);
        let rotated = eff_rot.abs() > 0.03;
        let cos_r = eff_rot.cos() as f32;
        let sin_r = eff_rot.sin() as f32;

        let chars: Vec<char> = text
            .chars()
            .take(512)
            .take_while(|&c| c != '\r' && c != '\n')
            .collect();
        if chars.is_empty() {
            return None;
        }

        let mut total_w = 0.0f32;
        for &ch in &chars {
            let m = *self
                .glyph_metrics_cache
                .entry((ch, quant_h))
                .or_insert_with(|| font.metrics(ch, quant_h as f32));
            total_w += m.advance_width * wf;
        }

        let mut pen_x = -total_w * align_x;
        let y_shift = px_h * 0.85 * align_y;
        let mut lx_min = pen_x;
        let mut lx_max = pen_x + total_w;
        let mut ly_min = f32::INFINITY;
        let mut ly_max = f32::NEG_INFINITY;
        for &ch in &chars {
            let m = self.glyph_metrics_cache[&(ch, quant_h)];
            let gw = m.width;
            let gh = m.height;
            if gw > 0 && gh > 0 {
                let gx0 = pen_x + (m.xmin as f32) * wf;
                let gx1 = gx0 + (gw as f32) * wf;
                let gy0 = -(m.ymin as f32 + gh as f32) + y_shift;
                let gy1 = gy0 + (gh as f32);
                lx_min = lx_min.min(gx0);
                lx_max = lx_max.max(gx1);
                ly_min = ly_min.min(gy0);
                ly_max = ly_max.max(gy1);
            }
            pen_x += m.advance_width * wf;
        }
        if !ly_min.is_finite() || !ly_max.is_finite() {
            ly_min = y_shift - px_h * 0.85;
            ly_max = y_shift;
        }
        const AA_PAD: f32 = 1.0;
        lx_min -= AA_PAD;
        lx_max += AA_PAD;
        ly_min -= AA_PAD;
        ly_max += AA_PAD;

        let (sx0, sy0, sx1, sy1) = if rotated {
            let corners = [
                (lx_min, ly_min),
                (lx_max, ly_min),
                (lx_max, ly_max),
                (lx_min, ly_max),
            ];
            let mut mnx = f32::INFINITY;
            let mut mny = f32::INFINITY;
            let mut mxx = f32::NEG_INFINITY;
            let mut mxy = f32::NEG_INFINITY;
            for (cx, cy) in corners {
                let rx = base_x + cx * cos_r - cy * sin_r;
                let ry = base_y + cx * sin_r + cy * cos_r;
                mnx = mnx.min(rx);
                mny = mny.min(ry);
                mxx = mxx.max(rx);
                mxy = mxy.max(ry);
            }
            (mnx as f64, mny as f64, mxx as f64, mxy as f64)
        } else {
            (
                (base_x + lx_min) as f64,
                (base_y + ly_min) as f64,
                (base_x + lx_max) as f64,
                (base_y + ly_max) as f64,
            )
        };
        Some((sx0, sy0, sx1, sy1))
    }

    #[allow(clippy::too_many_arguments)]
    fn push_screen_box(
        &mut self,
        text: String,
        etype: &str,
        layer: String,
        handle: Option<String>,
        anchor_world: (f64, f64),
        screen_box: (f64, f64, f64, f64),
        height_world: f64,
    ) {
        if text.is_empty() {
            return;
        }
        let (raw_x0, raw_y0, raw_x1, raw_y1) = screen_box;
        if !(raw_x0.is_finite() && raw_y0.is_finite() && raw_x1.is_finite() && raw_y1.is_finite()) {
            return;
        }
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        if raw_x1 < 0.0 || raw_x0 > wf || raw_y1 < 0.0 || raw_y0 > hf {
            return;
        }
        let (mut px0, mut py0, mut px1, mut py1) = (raw_x0, raw_y0, raw_x1, raw_y1);
        if let Some((cx0, cy0, cx1, cy1)) = self.clip_rect_px {
            if px1 < cx0 || px0 > cx1 || py1 < cy0 || py0 > cy1 {
                return;
            }
            px0 = px0.max(cx0);
            py0 = py0.max(cy0);
            px1 = px1.min(cx1);
            py1 = py1.min(cy1);
        }
        px0 = px0.clamp(0.0, wf);
        py0 = py0.clamp(0.0, hf);
        px1 = px1.clamp(0.0, wf);
        py1 = py1.clamp(0.0, hf);
        if px1 < px0 {
            std::mem::swap(&mut px0, &mut px1);
        }
        if py1 < py0 {
            std::mem::swap(&mut py0, &mut py1);
        }
        let (rx, ry) = self.vp.world_to_rotated(anchor_world.0, anchor_world.1);
        let height_px = (height_world.abs() * self.vp.scale).max(0.0);
        let norm_bbox = [
            (px0 / wf).clamp(0.0, 1.0),
            (py0 / hf).clamp(0.0, 1.0),
            (px1 / wf).clamp(0.0, 1.0),
            (py1 / hf).clamp(0.0, 1.0),
        ];
        self.out.push(PixelLabelItem {
            text,
            etype: etype.to_string(),
            layer,
            handle,
            world_xy: [rx, ry],
            pixel_bbox: [px0, py0, px1, py1],
            norm_bbox,
            height_px,
        });
    }

    fn collect_text(&mut self, t: &acadrust::entities::Text, mat: Mat2D, etype: &str, layer: String) {
        let font_name = self.style_font_name(&t.style);
        let txt = decode_cad_text_with_font_rs(&t.value, font_name).trim().to_string();
        if txt.is_empty() {
            return;
        }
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
        let (wf, align_x, align_y) = match t.horizontal_alignment {
            TextHorizontalAlignment::Center => (base_wf, 0.5f32, v_align_default),
            TextHorizontalAlignment::Middle => (base_wf, 0.5f32, 0.5f32),
            TextHorizontalAlignment::Right => (base_wf, 1.0f32, v_align_default),
            TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
                let p0 = t.insertion_point;
                let p1 = t.alignment_point.unwrap_or(p0);
                let span = (p1.x - p0.x).hypot(p1.y - p0.y);
                let n_ch = txt.chars().count().max(1) as f64;
                let fit_wf = if span > 1e-3 && eff_h > 1e-6 {
                    (span / (n_ch * eff_h * 0.92)).clamp(0.4, 1.4)
                } else {
                    base_wf
                };
                (fit_wf, 0.0f32, v_align_default)
            }
            _ => (base_wf, 0.0f32, v_align_default),
        };
        let (ox, oy) = text_anchor_ocs(t);
        let (wx, wy) = mat.apply(ox, oy);
        let h_world = eff_h.abs() * mat.scale_est();
        let eff_rot = effective_text_rot(t.rotation, t.normal.z, &mat);
        if let Some(sb) = self.measure_line_screen_bbox(
            Some(&t.style),
            &txt,
            wx,
            wy,
            h_world,
            eff_rot,
            wf,
            align_x,
            align_y,
        ) {
            let h_hex = Some(format!("{:X}", t.common.handle.value()));
            self.push_screen_box(txt, etype, layer, h_hex, (wx, wy), sb, h_world);
        }
    }

    fn collect_mtext(&mut self, m: &acadrust::entities::MText, mat: Mat2D, etype: &str, layer: String) {
        let font_name = self.style_font_name(&m.style);
        let raw = decode_cad_text_with_font_rs(&m.value, font_name);
        let txt = strip_mtext_formatting_with_font(&raw, font_name);
        if txt.is_empty() {
            return;
        }
        let (base_wf, base_h) = resolve_style_wf_h(&self.text_styles, &m.style, None, m.height, 0.78);
        let (h_eff, wf) = parse_mtext_leading_hw(&raw, base_h, base_wf);
        let lines = wrap_mtext_lines(&raw, h_eff, wf, m.rectangle_width);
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
        let h_world = h_eff.abs() * mat.scale_est();
        let line_step = h_eff * 1.32;
        let n_lines = lines.len() as f64;
        let cr = m.rotation.cos();
        let sr = m.rotation.sin();
        let eff_rot = effective_text_rot(m.rotation, m.normal.z, &mat);
        let mut ux0 = f64::INFINITY;
        let mut uy0 = f64::INFINITY;
        let mut ux1 = f64::NEG_INFINITY;
        let mut uy1 = f64::NEG_INFINITY;
        for (li, line) in lines.iter().enumerate() {
            let local_dy = match v_mode {
                0 => -((li as f64) + 0.5) * line_step,
                1 => ((n_lines - 1.0) * 0.5 - (li as f64)) * line_step,
                _ => ((n_lines - 1.0) - (li as f64) + 0.5) * line_step,
            };
            let lx = m.insertion_point.x - local_dy * sr;
            let ly = m.insertion_point.y + local_dy * cr;
            let (wx, wy) = mat.apply(lx, ly);
            if let Some((bx0, by0, bx1, by1)) = self.measure_line_screen_bbox(
                Some(&m.style),
                line,
                wx,
                wy,
                h_world,
                eff_rot,
                wf,
                align_x,
                0.5,
            ) {
                ux0 = ux0.min(bx0);
                uy0 = uy0.min(by0);
                ux1 = ux1.max(bx1);
                uy1 = uy1.max(by1);
            }
        }
        if ux0.is_finite() && uy0.is_finite() {
            let anchor_w = mat.apply(m.insertion_point.x, m.insertion_point.y);
            let h_hex = Some(format!("{:X}", m.common.handle.value()));
            self.push_screen_box(txt, etype, layer, h_hex, anchor_w, (ux0, uy0, ux1, uy1), h_world);
        }
    }

    fn collect_attrib(
        &mut self,
        att: &acadrust::entities::AttributeEntity,
        mat: Mat2D,
        parent_layer: &str,
    ) {
        if att.flags.invisible {
            return;
        }
        let font_name = self.style_font_name(&att.text_style);
        let txt = decode_cad_text_with_font_rs(&att.value, font_name).trim().to_string();
        if txt.is_empty() {
            return;
        }
        let eff_layer = self.effective_layer(&att.common.layer, parent_layer).to_string();
        if !self
            .layer_states
            .get(&eff_layer.to_ascii_lowercase())
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return;
        }
        if !self.vp_frozen_layers.is_empty()
            && self.vp_frozen_layers.contains(&eff_layer.to_ascii_lowercase())
        {
            return;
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
        let ap_ok = use_ap && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
        let pt = if ap_ok {
            att.alignment_point
        } else {
            att.insertion_point
        };
        let (ox, oy) = ocs_xy(att.normal.z, pt.x, pt.y);
        let (wx, wy) = mat.apply(ox, oy);
        let h_world = eff_h.abs() * mat.scale_est();
        let eff_rot = effective_text_rot(att.rotation, att.normal.z, &mat);
        if let Some(sb) = self.measure_line_screen_bbox(
            Some(&att.text_style),
            &txt,
            wx,
            wy,
            h_world,
            eff_rot,
            wf,
            align_x,
            align_y,
        ) {
            let h_hex = Some(format!("{:X}", att.common.handle.value()));
            self.push_screen_box(txt, "ATTRIB", eff_layer, h_hex, (wx, wy), sb, h_world);
        }
    }

    fn collect_block(
        &mut self,
        bname: &str,
        mat: Mat2D,
        depth: usize,
        stack: &mut Vec<String>,
        parent_layer: &str,
    ) {
        if depth >= 8 || bname.is_empty() || stack.iter().any(|s| s == bname) {
            return;
        }
        let br_opt = self.doc.block_records.get(bname);
        let is_xref_or_empty = br_opt
            .map(|br| br.flags.is_xref || br.flags.is_xref_overlay || br.entity_handles.is_empty())
            .unwrap_or(true);
        if is_xref_or_empty {
            if let Some(xref) = self.xref_map.get(&bname.to_ascii_lowercase()).copied() {
                let eff_mat = if let Some(br) = br_opt {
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
                let child_xref_map: HashMap<String, &'a ResolvedXref> = xref
                    .children
                    .iter()
                    .map(|c| (c.block_name.to_ascii_lowercase(), c))
                    .collect();
                let old_doc = self.doc;
                let old_ls = self.layer_states;
                let old_ts = std::mem::replace(&mut self.text_styles, xref.text_styles.clone());
                let old_tsf = std::mem::replace(
                    &mut self.text_style_fonts,
                    build_text_style_font_map(&xref.doc),
                );
                let old_xclip = std::mem::replace(&mut self.xclip_map, XClipMap::from_doc(&xref.doc));
                let old_xref_map = std::mem::replace(&mut self.xref_map, child_xref_map);

                self.doc = &xref.doc;
                self.layer_states = &xref.layer_states;

                stack.push(bname.to_string());
                if let Some(mbr) = xref.doc.block_records.get("*Model_Space") {
                    for h in &mbr.entity_handles {
                        if let Some(xe) = xref.doc.get_entity(*h) {
                            self.collect_entity(xe, eff_mat, depth + 1, stack, parent_layer);
                        }
                    }
                }
                stack.pop();

                self.doc = old_doc;
                self.layer_states = old_ls;
                self.text_styles = old_ts;
                self.text_style_fonts = old_tsf;
                self.xclip_map = old_xclip;
                self.xref_map = old_xref_map;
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
        stack.push(bname.to_string());
        for h in &br.entity_handles {
            if let Some(be) = self.doc.get_entity(*h) {
                self.collect_entity(be, eff_mat, depth + 1, stack, parent_layer);
            }
        }
        stack.pop();
    }

    fn collect_table(&mut self, tb: &acadrust::entities::Table, mat: Mat2D, eff_layer: &str) {
        let ly = eff_layer.to_string();
        let tb_handle = Some(format!("{:X}", tb.common.handle.value()));
        let mut seen_cell_texts: HashSet<String> = HashSet::new();
        let has_blk = !tb.block_name.is_empty()
            && self
                .doc
                .block_records
                .get(&tb.block_name)
                .map(|br| !br.entity_handles.is_empty())
                .unwrap_or(false);

        if has_blk {
            if let Some(tbr) = self.doc.block_records.get(&tb.block_name) {
                let tmat = mat.mul(&Mat2D::from_insert(
                    tb.insertion_point.x,
                    tb.insertion_point.y,
                    1.0,
                    1.0,
                    0.0,
                ));
                let handles = tbr.entity_handles.clone();
                for bh in handles {
                    let Some(be) = self.doc.get_entity(bh) else {
                        continue;
                    };
                    match be {
                        EntityType::MText(m) => {
                            let txt = strip_mtext_formatting(&decode_cad_text_rs(&m.value));
                            if !txt.is_empty() {
                                seen_cell_texts.insert(txt);
                            }
                            self.collect_mtext(m, tmat, "ACAD_TABLE_CELL", ly.clone());
                        }
                        EntityType::Text(t) => {
                            let txt = decode_cad_text_rs(&t.value).trim().to_string();
                            if !txt.is_empty() {
                                seen_cell_texts.insert(txt);
                            }
                            self.collect_text(t, tmat, "ACAD_TABLE_CELL", ly.clone());
                        }
                        _ => {}
                    }
                }
            }
        } else if let Some(layout) = MergedTableLayout::from_table(tb) {
            let base_ch = layout.base_text_height(tb);
            for (ri, row) in tb.rows.iter().enumerate() {
                for (ci, cell) in row.cells.iter().enumerate() {
                    let Some((rx0, ry_top, rx1, ry_bot)) = layout.anchor_rect(ri, ci) else {
                        continue;
                    };
                    let ctxt = resolve_table_cell_text(self.doc, cell);
                    if ctxt.is_empty() {
                        continue;
                    }
                    seen_cell_texts.insert(ctxt.clone());
                    let cw = (rx1 - rx0).abs().max(1.0);
                    let rh = (ry_top - ry_bot).abs().max(1.0);
                    let cx = 0.5 * (rx0 + rx1);
                    let cy = 0.5 * (ry_top + ry_bot);
                    let wf = 0.80f64;
                    let (eff_ch, wrapped) = fit_table_cell_lines(&ctxt, cw, rh, base_ch, wf);
                    let line_step = eff_ch * 1.24;
                    let n_l = wrapped.len() as f64;
                    let h_world = eff_ch * mat.scale_est();
                    let mut ux0 = f64::INFINITY;
                    let mut uy0 = f64::INFINITY;
                    let mut ux1 = f64::NEG_INFINITY;
                    let mut uy1 = f64::NEG_INFINITY;
                    for (li, line) in wrapped.iter().enumerate() {
                        let dy = ((n_l - 1.0) * 0.5 - (li as f64)) * line_step;
                        let (wx, wy) = mat.apply(cx, cy + dy);
                        if let Some((bx0, by0, bx1, by1)) = self.measure_line_screen_bbox(
                            None, line, wx, wy, h_world, 0.0, wf, 0.5, 0.5,
                        ) {
                            ux0 = ux0.min(bx0);
                            uy0 = uy0.min(by0);
                            ux1 = ux1.max(bx1);
                            uy1 = uy1.max(by1);
                        }
                    }
                    if ux0.is_finite() && uy0.is_finite() {
                        let anchor_w = mat.apply(cx, cy);
                        self.push_screen_box(
                            ctxt,
                            "ACAD_TABLE_CELL",
                            ly.clone(),
                            tb_handle.clone(),
                            anchor_w,
                            (ux0, uy0, ux1, uy1),
                            h_world,
                        );
                    }
                }
            }
        } else {
            let e_tb = EntityType::Table(Box::new(tb.clone()));
            let blk_empty = HashMap::new();
            if let Some(bb) = entity_bbox_rotated(self.doc, &e_tb, &blk_empty, 1.0, 0.0, false) {
                let n_rows = tb.rows.len().max(1) as f64;
                let cell_h = ((bb.3 - bb.1) / n_rows).abs().max(1.0) * 0.4;
                for (ri, row) in tb.rows.iter().enumerate() {
                    let n_cols = row.cells.len().max(1) as f64;
                    for (ci, cell) in row.cells.iter().enumerate() {
                        let ctxt = resolve_table_cell_text(self.doc, cell);
                        if ctxt.is_empty() {
                            continue;
                        }
                        seen_cell_texts.insert(ctxt.clone());
                        let x0 = bb.0 + (bb.2 - bb.0) * (ci as f64 / n_cols);
                        let x1 = bb.0 + (bb.2 - bb.0) * ((ci + 1) as f64 / n_cols);
                        let y1 = bb.3 - (bb.3 - bb.1) * (ri as f64 / n_rows);
                        let y0 = bb.3 - (bb.3 - bb.1) * ((ri + 1) as f64 / n_rows);
                        let cx = 0.5 * (x0 + x1);
                        let cy = 0.5 * (y0 + y1);
                        let anchor_w = mat.apply(cx, cy);
                        let p0 = self.vp.to_px(mat.apply(x0, y1).0, mat.apply(x0, y1).1);
                        let p1 = self.vp.to_px(mat.apply(x1, y0).0, mat.apply(x1, y0).1);
                        self.push_screen_box(
                            ctxt,
                            "ACAD_TABLE_CELL",
                            ly.clone(),
                            tb_handle.clone(),
                            anchor_w,
                            (p0.0.min(p1.0), p0.1.min(p1.1), p0.0.max(p1.0), p0.1.max(p1.1)),
                            cell_h * mat.scale_est(),
                        );
                    }
                }
            }
        }

        // Field handle fallback
        for &fh in &tb.field_handles {
            let ftxt = resolve_field_object_text(self.doc, fh, 0);
            if !ftxt.is_empty() && !seen_cell_texts.contains(&ftxt) {
                seen_cell_texts.insert(ftxt.clone());
                let (wx, wy) = mat.apply(tb.insertion_point.x, tb.insertion_point.y);
                let h_world = 5.0 * mat.scale_est();
                if let Some(sb) = self.measure_line_screen_bbox(
                    None, &ftxt, wx, wy, h_world, 0.0, 0.80, 0.0, 0.5,
                ) {
                    self.push_screen_box(
                        ftxt,
                        "ACAD_TABLE_CELL",
                        ly.clone(),
                        tb_handle.clone(),
                        (wx, wy),
                        sb,
                        h_world,
                    );
                }
            }
        }
    }

    fn collect_entity(
        &mut self,
        e: &EntityType,
        mat: Mat2D,
        depth: usize,
        stack: &mut Vec<String>,
        parent_layer: &str,
    ) {
        if !entity_is_visible(e, self.layer_states) {
            return;
        }
        let c = e.common();
        let eff_layer = self.effective_layer(&c.layer, parent_layer).to_string();
        if !self
            .layer_states
            .get(&eff_layer.to_ascii_lowercase())
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return;
        }
        if !self.vp_frozen_layers.is_empty()
            && self.vp_frozen_layers.contains(&eff_layer.to_ascii_lowercase())
        {
            return;
        }
        match e {
            EntityType::Text(t) => {
                self.collect_text(t, mat, "TEXT", eff_layer);
            }
            EntityType::MText(m) => {
                self.collect_mtext(m, mat, "MTEXT", eff_layer);
            }
            EntityType::AttributeEntity(att) => {
                self.collect_attrib(att, mat, parent_layer);
            }
            EntityType::MultiLeader(ml) => {
                let txt = strip_mtext_formatting(&ml.context.text_string);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(ml.context.text_location.x, ml.context.text_location.y);
                    let h_world = ml.context.text_height.abs() * mat.scale_est();
                    let rot = effective_text_rot(ml.context.text_rotation, ml.context.text_normal.z, &mat);
                    if let Some(sb) = self.measure_line_screen_bbox(
                        None, &txt, wx, wy, h_world, rot, 0.78, 0.0, 0.5,
                    ) {
                        self.push_screen_box(
                            txt,
                            "MULTILEADER",
                            eff_layer,
                            Some(format!("{:X}", c.handle.value())),
                            (wx, wy),
                            sb,
                            h_world,
                        );
                    }
                }
            }
            EntityType::Dimension(d) => {
                let base = d.base();
                let before = self.out.len();
                if !base.block_name.is_empty()
                    && self
                        .doc
                        .block_records
                        .get(&base.block_name)
                        .map(|br| !br.entity_handles.is_empty())
                        .unwrap_or(false)
                {
                    self.collect_block(&base.block_name, mat, depth, stack, &eff_layer);
                }
                if self.out.len() == before {
                    let ov = decode_cad_text_rs(&base.text).trim().to_string();
                    let m = d.measurement();
                    let shown = if m.is_finite() {
                        format_dim_override_text(&ov, m)
                    } else if !ov.is_empty() && ov != "<>" {
                        ov
                    } else {
                        String::new()
                    };
                    if !shown.is_empty() {
                        let (wx, wy) = mat.apply(base.text_middle_point.x, base.text_middle_point.y);
                        let h_world = (if self.doc.header.text_height > 0.0 {
                            self.doc.header.text_height
                        } else {
                            2.5
                        }) * mat.scale_est();
                        let rot = effective_text_rot(base.text_rotation, base.normal.z, &mat);
                        if let Some(sb) = self.measure_line_screen_bbox(
                            None, &shown, wx, wy, h_world, rot, 0.80, 0.5, 0.5,
                        ) {
                            self.push_screen_box(
                                shown,
                                "DIMENSION",
                                eff_layer,
                                Some(format!("{:X}", c.handle.value())),
                                (wx, wy),
                                sb,
                                h_world,
                            );
                        }
                    }
                }
            }
            EntityType::Tolerance(tol) => {
                let txt = strip_mtext_formatting(&tol.text);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                    let h_world = 3.0 * mat.scale_est();
                    let rot = effective_text_rot(
                        tol.direction.y.atan2(tol.direction.x),
                        tol.normal.z,
                        &mat,
                    );
                    if let Some(sb) = self.measure_line_screen_bbox(
                        None, &txt, wx, wy, h_world, rot, 0.85, 0.0, 0.5,
                    ) {
                        self.push_screen_box(
                            txt,
                            "TOLERANCE",
                            eff_layer,
                            Some(format!("{:X}", c.handle.value())),
                            (wx, wy),
                            sb,
                            h_world,
                        );
                    }
                }
            }
            EntityType::Table(tb) => {
                self.collect_table(tb, mat, &eff_layer);
            }
            EntityType::Insert(ins) => {
                for att in &ins.attributes {
                    self.collect_attrib(att, mat, &eff_layer);
                }
                let old_clip = self.clip_rect_px;
                if let Some((cx0, cy0, cx1, cy1)) =
                    resolve_insert_xclip_wcs_indexed(self.doc, &self.xclip_map, ins)
                {
                    let corners = [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)];
                    let mut px0 = f64::INFINITY;
                    let mut py0 = f64::INFINITY;
                    let mut px1 = f64::NEG_INFINITY;
                    let mut py1 = f64::NEG_INFINITY;
                    for &(kx, ky) in &corners {
                        let (wx, wy) = mat.apply(kx, ky);
                        let (sx, sy) = self.vp.to_px(wx, wy);
                        px0 = px0.min(sx);
                        py0 = py0.min(sy);
                        px1 = px1.max(sx);
                        py1 = py1.max(sy);
                    }
                    let mut next_clip = (px0, py0, px1, py1);
                    if let Some((ox0, oy0, ox1, oy1)) = old_clip {
                        next_clip = (
                            next_clip.0.max(ox0),
                            next_clip.1.max(oy0),
                            next_clip.2.min(ox1),
                            next_clip.3.min(oy1),
                        );
                    }
                    if next_clip.2 <= next_clip.0 || next_clip.3 <= next_clip.1 {
                        return;
                    }
                    self.clip_rect_px = Some(next_clip);
                }
                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                let cols = (ins.column_count.max(1) as usize).min(crate::MAX_MINSERT_GRID);
                let rows = (ins.row_count.max(1) as usize).min(crate::MAX_MINSERT_GRID);
                let cr = ins.rotation.cos();
                let sr = ins.rotation.sin();
                let eff_sx = mir * ins.x_scale();
                let eff_rot = mir * ins.rotation;
                for r in 0..rows {
                    for col in 0..cols {
                        let gx = (col as f64) * ins.column_spacing;
                        let gy = (r as f64) * ins.row_spacing;
                        let ox = mir * (ins.insert_point.x + gx * cr - gy * sr);
                        let oy = ins.insert_point.y + gx * sr + gy * cr;
                        let sub_mat =
                            mat.mul(&Mat2D::from_insert(ox, oy, eff_sx, ins.y_scale(), eff_rot));
                        self.collect_block(&ins.block_name, sub_mat, depth, stack, &eff_layer);
                    }
                }
                self.clip_rect_px = old_clip;
            }
            _ => {}
        }
    }
}

/// Export pixel-space bounding boxes for every visible text/annotation intersecting a rendered image.
#[allow(clippy::too_many_arguments)]
pub fn export_labels_json_rs(
    path_str: &str,
    out_json_path: &str,
    layout_arg: &str,
    auto_rotate: bool,
    bbox_override: Option<(f64, f64, f64, f64)>,
    rendered_width: u32,
    rendered_height: u32,
    rendered_bbox: [f64; 4],
) -> Result<LabelsExportOutcome, String> {
    if rendered_width == 0 || rendered_height == 0 {
        return Err("InvalidDimensions: rendered_width and rendered_height must be > 0".to_string());
    }
    if !rendered_bbox.iter().all(|v| v.is_finite()) {
        return Err("InvalidBBox: rendered_bbox coordinates must be finite numbers".to_string());
    }
    if let Some(b) = bbox_override {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err("InvalidBBox: bbox_override coordinates must be finite numbers".to_string());
        }
    }

    let path = Path::new(path_str);
    let (doc, _probe, _doc_hit) = load_cached_doc(path)?;
    let layer_states = build_layer_states(&doc);
    let (raw_layout, _br_h, ents, _layouts) = resolve_active_layout(&doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(&doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };

    let vp = SvgViewport::from_rendered(rendered_bbox, rendered_width, rendered_height, ucs_deg);
    let resolved_xrefs = resolve_xrefs_rs(&doc, path, 4);
    let xref_map: HashMap<String, &ResolvedXref> = resolved_xrefs
        .iter()
        .map(|x| (x.block_name.to_ascii_lowercase(), x))
        .collect();

    let mut ps_viewports: Vec<&acadrust::entities::Viewport> = Vec::new();
    for &e in &ents {
        if entity_is_visible(e, &layer_states) {
            if let EntityType::Viewport(vpe) = e {
                if is_renderable_ps_viewport(vpe) {
                    ps_viewports.push(vpe);
                }
            }
        }
    }

    let mut ctx = LabelCollectCtx {
        doc: &doc,
        layer_states: &layer_states,
        text_styles: build_text_style_map(&doc),
        text_style_fonts: build_text_style_font_map(&doc),
        xclip_map: XClipMap::from_doc(&doc),
        shx_registry: cached_shx_registry(None),
        font: load_font(None),
        glyph_metrics_cache: HashMap::with_capacity(256),
        xref_map,
        vp: &vp,
        clip_rect_px: None,
        vp_frozen_layers: HashSet::new(),
        out: Vec::new(),
    };
    let mut stack = Vec::new();

    if !raw_layout.eq_ignore_ascii_case("Model") && !ps_viewports.is_empty() {
        let layer_name_by_handle: HashMap<Handle, String> = doc
            .layers
            .iter()
            .map(|ly| (ly.handle, ly.name.clone()))
            .collect();
        let msp_ents: Vec<&EntityType> = doc
            .block_records
            .get("*Model_Space")
            .map(|br| {
                br.entity_handles
                    .iter()
                    .filter_map(|h| doc.get_entity(*h))
                    .collect()
            })
            .unwrap_or_default();

        for vpe in &ps_viewports {
            let hw = vpe.width * 0.5;
            let hh = vpe.height * 0.5;
            let (px0, py0) = vp.to_px(vpe.center.x - hw, vpe.center.y + hh);
            let (px1, py1) = vp.to_px(vpe.center.x + hw, vpe.center.y - hh);
            let rx0 = px0.min(px1).clamp(0.0, vp.width as f64);
            let ry0 = py0.min(py1).clamp(0.0, vp.height as f64);
            let rx1 = px0.max(px1).clamp(0.0, vp.width as f64);
            let ry1 = py0.max(py1).clamp(0.0, vp.height as f64);
            if rx1 - rx0 < 1.0 || ry1 - ry0 < 1.0 {
                continue;
            }
            ctx.clip_rect_px = Some((rx0, ry0, rx1, ry1));
            ctx.vp_frozen_layers.clear();
            for fh in &vpe.frozen_layers {
                if let Some(lname) = layer_name_by_handle.get(fh) {
                    ctx.vp_frozen_layers.insert(lname.to_ascii_lowercase());
                }
            }
            let vp_mat = viewport_model_to_paper_mat(vpe);
            for &me in &msp_ents {
                ctx.collect_entity(me, vp_mat, 0, &mut stack, "");
            }
            ctx.clip_rect_px = None;
            ctx.vp_frozen_layers.clear();
        }
    }

    for &e in &ents {
        ctx.collect_entity(e, Mat2D::identity(), 0, &mut stack, "");
    }

    // Deduplicate identical overlapping labels (within 0.5 px)
    let mut dedup: Vec<PixelLabelItem> = Vec::with_capacity(ctx.out.len());
    for item in ctx.out {
        let dup = dedup.iter().rev().take(32).any(|d| {
            d.text == item.text
                && d.etype == item.etype
                && (d.pixel_bbox[0] - item.pixel_bbox[0]).abs() < 0.5
                && (d.pixel_bbox[1] - item.pixel_bbox[1]).abs() < 0.5
        });
        if !dup {
            dedup.push(item);
        }
    }

    let out_path = Path::new(out_json_path);
    ensure_parent_dir(out_path)?;
    let payload = LabelsJsonPayload {
        ok: true,
        image_width: rendered_width,
        image_height: rendered_height,
        cad_bbox: rendered_bbox,
        label_count: dedup.len(),
        labels: &dedup,
    };
    let json_str = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("Failed to serialize labels JSON: {e}"))?;
    fs::write(out_path, json_str)
        .map_err(|e| format!("Failed to write labels JSON {}: {e}", out_path.display()))?;

    Ok(LabelsExportOutcome {
        ok: true,
        out_json_path: out_json_path.to_string(),
        image_width: rendered_width,
        image_height: rendered_height,
        cad_bbox: rendered_bbox,
        label_count: dedup.len(),
        labels: dedup,
    })
}

// ---------------------------------------------------------------------------
// 2. Pure-Rust Vector SVG Exporter
// ---------------------------------------------------------------------------

struct SvgCtx<'a> {
    doc: &'a CadDocument,
    layer_states: &'a HashMap<String, LayerState>,
    text_styles: HashMap<String, (f64, f64)>,
    text_style_fonts: HashMap<String, (String, String)>,
    xclip_map: XClipMap,
    xref_map: HashMap<String, &'a ResolvedXref>,
    linetypes: HashMap<String, Vec<f64>>,
    lt_by_handle: HashMap<Handle, String>,
    global_lt_scale: f64,
    vp: &'a SvgViewport,
    lut: &'a PaletteLut,
    vp_frozen_layers: HashSet<String>,
    active_clip_id: Option<String>,
    base_stroke_w: f32,
    subpixel_cull: bool,
    mega_guard: bool,
    defs_buf: String,
    clip_seq: usize,
    layer_order: Vec<String>,
    layer_bufs: HashMap<String, String>,
    elements_written: usize,
    text_elements: usize,
}

impl<'a> SvgCtx<'a> {
    fn layer_buf_mut(&mut self, layer: &str) -> &mut String {
        let key = if layer.is_empty() { "0" } else { layer };
        self.layer_bufs.entry(key.to_string()).or_insert_with(|| {
            self.layer_order.push(key.to_string());
            String::with_capacity(256)
        })
    }

    #[inline]
    fn style_font_name<'s>(&'s self, style_name: &str) -> &'s str {
        self.text_style_fonts
            .get(&style_name.to_ascii_lowercase())
            .map(|(ff, _)| ff.as_str())
            .unwrap_or("")
    }

    #[inline]
    fn effective_layer<'s>(&self, raw_layer: &'s str, parent_layer: &'s str) -> &'s str {
        if raw_layer == "0" && !parent_layer.is_empty() {
            parent_layer
        } else {
            raw_layer
        }
    }

    fn resolve_entity_linetype_name(&self, e: &EntityType, eff_layer: &str, parent_lt: &str) -> String {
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
                .layer_states
                .get(&eff_layer.to_ascii_lowercase())
                .map(|ls| ls.linetype.to_ascii_lowercase())
                .unwrap_or_else(|| "continuous".to_string());
        }
        raw
    }

    fn resolve_dash_array(&self, lt_lower: &str, ent_scale: f64, px_scale: f64) -> Option<Vec<f32>> {
        if lt_lower.is_empty()
            || lt_lower == "continuous"
            || lt_lower == "bylayer"
            || lt_lower == "byblock"
        {
            return None;
        }
        let eff_scale = (ent_scale.abs().max(1e-4)) * self.global_lt_scale * px_scale;
        if let Some(elems) = self.linetypes.get(lt_lower) {
            if let Some(d) = elems_to_dash_vec(elems, eff_scale) {
                return Some(d);
            }
        }
        name_fallback_dash_px(lt_lower)
    }

    fn fmt_dash_attr(dash: Option<&[f32]>) -> String {
        let Some(arr) = dash else {
            return String::new();
        };
        if arr.is_empty() {
            return String::new();
        }
        let mut s = String::from(" stroke-dasharray=\"");
        for (i, v) in arr.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(s, "{:.1}", v);
        }
        s.push('"');
        s
    }

    fn fmt_clip_attr(&self, override_clip: Option<&str>) -> String {
        let cid = override_clip.or(self.active_clip_id.as_deref());
        match cid {
            Some(id) => format!(" clip-path=\"url(#{id})\""),
            None => String::new(),
        }
    }

    fn emit_stroke_path(
        &mut self,
        layer: &str,
        pts: &[(f64, f64)],
        closed: bool,
        rgb: (u8, u8, u8),
        lw_mul: f32,
        dash: Option<&[f32]>,
        alpha_u8: u8,
        override_clip: Option<&str>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let mut px_pts: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for &(wx, wy) in pts {
            let (px, py) = self.vp.to_px(wx, wy);
            if !px.is_finite() || !py.is_finite() {
                continue;
            }
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
            if self.mega_guard {
                if let Some(&(lx, ly)) = px_pts.last() {
                    if (px - lx).hypot(py - ly) < 0.25 {
                        continue;
                    }
                }
            }
            px_pts.push((px, py));
        }

        if self.mega_guard {
            if let Some(&(wx, wy)) = pts.last() {
                let (px, py) = self.vp.to_px(wx, wy);
                if px.is_finite() && py.is_finite() {
                    if let Some(&(lx, ly)) = px_pts.last() {
                        if (px - lx).hypot(py - ly) >= 0.05 {
                            px_pts.push((px, py));
                        }
                    }
                }
            }
        }

        if px_pts.len() < 2 {
            return;
        }
        if (self.mega_guard || self.subpixel_cull)
            && (max_x - min_x) < 0.25
            && (max_y - min_y) < 0.25
        {
            return;
        }

        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        if max_x < -32.0 || min_x > wf + 32.0 || max_y < -32.0 || min_y > hf + 32.0 {
            return;
        }

        let hex = fmt_hex(rgb);
        let sw = (self.base_stroke_w * lw_mul).max(0.45);
        let dash_attr = Self::fmt_dash_attr(dash);
        let op_attr = if alpha_u8 < 255 {
            format!(" stroke-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
        } else {
            String::new()
        };
        let clip_attr = self.fmt_clip_attr(override_clip);

        if px_pts.len() == 2 && !closed {
            let line = format!(
                "  <line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{hex}\" stroke-width=\"{sw:.2}\"{dash_attr}{op_attr}{clip_attr}/>\n",
                fmt_coord(px_pts[0].0),
                fmt_coord(px_pts[0].1),
                fmt_coord(px_pts[1].0),
                fmt_coord(px_pts[1].1),
            );
            self.layer_buf_mut(layer).push_str(&line);
        } else {
            let mut d = String::with_capacity(px_pts.len() * 14);
            let _ = write!(d, "M{} {}", fmt_coord(px_pts[0].0), fmt_coord(px_pts[0].1));
            for &(px, py) in &px_pts[1..] {
                let _ = write!(d, " L{} {}", fmt_coord(px), fmt_coord(py));
            }
            if closed {
                d.push('Z');
            }
            let elem = format!(
                "  <path d=\"{d}\" stroke=\"{hex}\" stroke-width=\"{sw:.2}\"{dash_attr}{op_attr}{clip_attr}/>\n"
            );
            self.layer_buf_mut(layer).push_str(&elem);
        }
        self.elements_written += 1;
    }

    fn emit_stroke_edges(
        &mut self,
        layer: &str,
        edges: &[((f64, f64), (f64, f64))],
        mat: Mat2D,
        rgb: (u8, u8, u8),
        lw_mul: f32,
        dash: Option<&[f32]>,
        alpha_u8: u8,
    ) {
        if edges.is_empty() {
            return;
        }
        let mut d = String::with_capacity(edges.len().min(4096) * 24);
        let mut count = 0usize;
        for &(p0, p1) in edges {
            let w0 = mat.apply(p0.0, p0.1);
            let w1 = mat.apply(p1.0, p1.1);
            let (s0x, s0y) = self.vp.to_px(w0.0, w0.1);
            let (s1x, s1y) = self.vp.to_px(w1.0, w1.1);
            if !s0x.is_finite() || !s0y.is_finite() || !s1x.is_finite() || !s1y.is_finite() {
                continue;
            }
            if self.mega_guard && (s1x - s0x).hypot(s1y - s0y) < 0.25 {
                continue;
            }
            let _ = write!(
                d,
                "M{} {} L{} {} ",
                fmt_coord(s0x),
                fmt_coord(s0y),
                fmt_coord(s1x),
                fmt_coord(s1y)
            );
            count += 1;
        }
        if count == 0 {
            return;
        }
        let hex = fmt_hex(rgb);
        let sw = (self.base_stroke_w * lw_mul).max(0.45);
        let dash_attr = Self::fmt_dash_attr(dash);
        let op_attr = if alpha_u8 < 255 {
            format!(" stroke-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
        } else {
            String::new()
        };
        let clip_attr = self.fmt_clip_attr(None);
        let elem = format!(
            "  <path d=\"{}\" stroke=\"{hex}\" stroke-width=\"{sw:.2}\"{dash_attr}{op_attr}{clip_attr}/>\n",
            d.trim_end()
        );
        self.layer_buf_mut(layer).push_str(&elem);
        self.elements_written += 1;
    }

    fn emit_fill_polys(
        &mut self,
        layer: &str,
        loops: &[Vec<(f64, f64)>],
        rgb: (u8, u8, u8),
        alpha_u8: u8,
        even_odd: bool,
    ) {
        let mut d = String::new();
        let mut any = false;
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        let mut g_min_x = f64::INFINITY;
        let mut g_min_y = f64::INFINITY;
        let mut g_max_x = f64::NEG_INFINITY;
        let mut g_max_y = f64::NEG_INFINITY;

        for pts in loops {
            if pts.len() < 3 {
                continue;
            }
            let mut kept: Vec<(f64, f64)> = Vec::with_capacity(pts.len().min(65536));
            for &(wx, wy) in pts.iter().take(65536) {
                let (px, py) = self.vp.to_px(wx, wy);
                if !px.is_finite() || !py.is_finite() {
                    continue;
                }
                g_min_x = g_min_x.min(px);
                g_min_y = g_min_y.min(py);
                g_max_x = g_max_x.max(px);
                g_max_y = g_max_y.max(py);
                if self.mega_guard {
                    if let Some(&(lx, ly)) = kept.last() {
                        if (px - lx).hypot(py - ly) < 0.25 {
                            continue;
                        }
                    }
                }
                kept.push((px, py));
            }
            if kept.len() >= 3 {
                let _ = write!(d, "M{} {}", fmt_coord(kept[0].0), fmt_coord(kept[0].1));
                for &(px, py) in &kept[1..] {
                    let _ = write!(d, " L{} {}", fmt_coord(px), fmt_coord(py));
                }
                d.push_str("Z ");
                any = true;
            }
        }
        if !any {
            return;
        }
        if (self.mega_guard || self.subpixel_cull)
            && (g_max_x - g_min_x) < 0.25
            && (g_max_y - g_min_y) < 0.25
        {
            return;
        }
        if g_max_x < -32.0 || g_min_x > wf + 32.0 || g_max_y < -32.0 || g_min_y > hf + 32.0 {
            return;
        }
        let hex = fmt_hex(rgb);
        let rule_attr = if even_odd { " fill-rule=\"evenodd\"" } else { "" };
        let op_attr = if alpha_u8 < 255 {
            format!(" fill-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
        } else {
            String::new()
        };
        let clip_attr = self.fmt_clip_attr(None);
        let elem = format!(
            "  <path d=\"{}\" fill=\"{hex}\" stroke=\"none\"{rule_attr}{op_attr}{clip_attr}/>\n",
            d.trim_end()
        );
        self.layer_buf_mut(layer).push_str(&elem);
        self.elements_written += 1;
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_svg_text(
        &mut self,
        layer: &str,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        align_x: f32,
        align_y: f32,
        underlined: bool,
        rgb: (u8, u8, u8),
        alpha_u8: u8,
    ) {
        if text.is_empty() {
            return;
        }
        let font_px = height_world.abs() * self.vp.scale * 1.28;
        if font_px < 0.35 && (self.mega_guard || self.subpixel_cull) {
            return;
        }
        let font_px = font_px.clamp(1.5, 220.0);
        let (bx, by) = self.vp.to_px(wx, wy);
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        if !bx.is_finite()
            || !by.is_finite()
            || bx < -500.0
            || bx > wf + 500.0
            || by < -250.0
            || by > hf + 250.0
        {
            return;
        }

        let anchor_attr = if (align_x - 0.5).abs() < 0.1 {
            " text-anchor=\"middle\""
        } else if align_x >= 0.9 {
            " text-anchor=\"end\""
        } else {
            ""
        };
        let baseline_attr = if (align_y - 0.5).abs() < 0.1 {
            " dominant-baseline=\"central\""
        } else if align_y >= 0.9 {
            " dominant-baseline=\"hanging\""
        } else {
            ""
        };
        let eff_rot_deg = -(rot_rad - self.vp.ucs_rad()).to_degrees();
        let rot_attr = if eff_rot_deg.abs() > 0.05 {
            format!(
                " transform=\"rotate({} {} {})\"",
                fmt_coord(eff_rot_deg),
                fmt_coord(bx),
                fmt_coord(by)
            )
        } else {
            String::new()
        };
        let ul_attr = if underlined {
            " text-decoration=\"underline\""
        } else {
            ""
        };
        let op_attr = if alpha_u8 < 255 {
            format!(" fill-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
        } else {
            String::new()
        };
        let clip_attr = self.fmt_clip_attr(None);
        let hex = fmt_hex(rgb);
        let escaped = escape_xml(text);
        let elem = format!(
            "  <text x=\"{}\" y=\"{}\" font-size=\"{}\" font-family=\"Noto Sans CJK SC, Microsoft YaHei, PingFang SC, DejaVu Sans, sans-serif\" fill=\"{hex}\" stroke=\"none\"{anchor_attr}{baseline_attr}{rot_attr}{ul_attr}{op_attr}{clip_attr}>{escaped}</text>\n",
            fmt_coord(bx),
            fmt_coord(by),
            fmt_coord(font_px),
        );
        self.layer_buf_mut(layer).push_str(&elem);
        self.elements_written += 1;
        self.text_elements += 1;
    }

    fn draw_block(
        &mut self,
        bname: &str,
        mat: Mat2D,
        parent_rgb: (u8, u8, u8),
        parent_lt: &str,
        parent_layer: &str,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        if depth >= 8 || bname.is_empty() || stack.iter().any(|s| s == bname) {
            return;
        }
        let br_opt = self.doc.block_records.get(bname);
        let is_xref_or_empty = br_opt
            .map(|br| br.flags.is_xref || br.flags.is_xref_overlay || br.entity_handles.is_empty())
            .unwrap_or(true);
        if is_xref_or_empty {
            if let Some(xref) = self.xref_map.get(&bname.to_ascii_lowercase()).copied() {
                let eff_mat = if let Some(br) = br_opt {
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
                let child_xref_map: HashMap<String, &'a ResolvedXref> = xref
                    .children
                    .iter()
                    .map(|c| (c.block_name.to_ascii_lowercase(), c))
                    .collect();
                let (child_lt, child_lt_h) = build_linetype_tables(&xref.doc);
                let old_doc = self.doc;
                let old_ls = self.layer_states;
                let old_ts = std::mem::replace(&mut self.text_styles, xref.text_styles.clone());
                let old_tsf = std::mem::replace(
                    &mut self.text_style_fonts,
                    build_text_style_font_map(&xref.doc),
                );
                let old_xclip = std::mem::replace(&mut self.xclip_map, XClipMap::from_doc(&xref.doc));
                let old_lt = std::mem::replace(&mut self.linetypes, child_lt);
                let old_lt_h = std::mem::replace(&mut self.lt_by_handle, child_lt_h);
                let old_xref_map = std::mem::replace(&mut self.xref_map, child_xref_map);
                let old_lt_scale = self.global_lt_scale;

                self.doc = &xref.doc;
                self.layer_states = &xref.layer_states;
                self.global_lt_scale = xref.doc.header.linetype_scale.abs().max(1e-4);

                stack.push(bname.to_string());
                if let Some(mbr) = xref.doc.block_records.get("*Model_Space") {
                    for h in &mbr.entity_handles {
                        if let Some(xe) = xref.doc.get_entity(*h) {
                            self.draw_entity(xe, eff_mat, parent_rgb, parent_lt, parent_layer, depth + 1, stack);
                        }
                    }
                }
                stack.pop();

                self.doc = old_doc;
                self.layer_states = old_ls;
                self.text_styles = old_ts;
                self.text_style_fonts = old_tsf;
                self.xclip_map = old_xclip;
                self.linetypes = old_lt;
                self.lt_by_handle = old_lt_h;
                self.xref_map = old_xref_map;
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
        stack.push(bname.to_string());
        for h in &br.entity_handles {
            if let Some(be) = self.doc.get_entity(*h) {
                self.draw_entity(be, eff_mat, parent_rgb, parent_lt, parent_layer, depth + 1, stack);
            }
        }
        stack.pop();
    }

    fn draw_entity(
        &mut self,
        e: &EntityType,
        mat: Mat2D,
        parent_rgb: (u8, u8, u8),
        parent_lt: &str,
        parent_layer: &str,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        if !entity_is_visible(e, self.layer_states) {
            return;
        }
        let c = e.common();
        let layer = self.effective_layer(&c.layer, parent_layer).to_string();
        let layer_lower = layer.to_ascii_lowercase();
        if !self
            .layer_states
            .get(&layer_lower)
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return;
        }
        if !self.vp_frozen_layers.is_empty() && self.vp_frozen_layers.contains(&layer_lower) {
            return;
        }
        let rgb = self.lut.resolve(c.color, &layer, self.layer_states, parent_rgb);
        let mut lw_mul = self.lut.lw_mul(c.color, &layer, self.layer_states);
        if (lw_mul - 1.0).abs() <= 0.02 {
            let mm = match c.line_weight {
                LineWeight::ByLayer => self.layer_states.get(&layer_lower).and_then(|ls| ls.lineweight_mm),
                LineWeight::Value(_) => c.line_weight.millimeters(),
                _ => None,
            };
            if let Some(m) = mm.filter(|&v| v > 0.0) {
                lw_mul = (m / 0.25).clamp(0.55, 2.8) as f32;
            }
        }
        let px_scale = self.vp.scale * mat.scale_est();
        let lt_name = self.resolve_entity_linetype_name(e, &layer, parent_lt);
        let dash = self.resolve_dash_array(&lt_name, c.linetype_scale, px_scale);
        let alpha_u8 = transparency_to_alpha_u8(c.transparency);
        let mat_rot = mat.c.atan2(mat.a);

        match e {
            EntityType::Line(l) => {
                let p0 = mat.apply(l.start.x, l.start.y);
                let p1 = mat.apply(l.end.x, l.end.y);
                self.emit_stroke_path(&layer, &[p0, p1], false, rgb, lw_mul, dash.as_deref(), alpha_u8, None);
            }
            EntityType::LwPolyline(lp) => {
                if lp.vertices.len() < 2 {
                    return;
                }
                let n = lp.vertices.len();
                let segs = if lp.is_closed { n } else { n - 1 };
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
                            let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                            let (wx, wy) = mat.apply(ox, oy);
                            (
                                wx,
                                wy,
                                v.start_width * mat.scale_est(),
                                v.end_width * mat.scale_est(),
                            )
                        })
                        .collect();
                    let quads = build_var_width_quads(&wverts, lp.is_closed);
                    if !quads.is_empty() {
                        self.emit_fill_polys(&layer, &quads, rgb, alpha_u8, true);
                    }
                    let center_pts: Vec<(f64, f64)> = wverts.iter().map(|v| (v.0, v.1)).collect();
                    self.emit_stroke_path(
                        &layer,
                        &center_pts,
                        lp.is_closed,
                        rgb,
                        lw_mul,
                        dash.as_deref(),
                        alpha_u8,
                        None,
                    );
                    return;
                }
                let b_sign = if lp.normal.z < -0.999 { -1.0 } else { 1.0 };
                let mut local_pts: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
                local_pts.push(ocs_xy(lp.normal.z, lp.vertices[0].location.x, lp.vertices[0].location.y));
                for i in 0..segs {
                    let v0 = &lp.vertices[i];
                    let v1 = &lp.vertices[(i + 1) % n];
                    let p0 = ocs_xy(lp.normal.z, v0.location.x, v0.location.y);
                    let p1 = ocs_xy(lp.normal.z, v1.location.x, v1.location.y);
                    append_bulge_arc(&mut local_pts, p0, p1, v0.bulge * b_sign, px_scale);
                }
                let world_pts: Vec<(f64, f64)> = local_pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                let eff_mul = if lp.constant_width > 1e-6 {
                    let cw_px = (lp.constant_width * px_scale) as f32;
                    (cw_px / self.base_stroke_w.max(0.2)).clamp(lw_mul, 6.0)
                } else {
                    lw_mul
                };
                self.emit_stroke_path(
                    &layer,
                    &world_pts,
                    lp.is_closed,
                    rgb,
                    eff_mul,
                    dash.as_deref(),
                    alpha_u8,
                    None,
                );
            }
            EntityType::Polyline2D(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let n = p.vertices.len();
                let closed = p.flags.is_closed();
                let segs = if closed { n } else { n - 1 };
                let b_sign = if p.normal.z < -0.999 { -1.0 } else { 1.0 };
                let mut pts = Vec::with_capacity(n + 8);
                pts.push(ocs_xy(p.normal.z, p.vertices[0].location.x, p.vertices[0].location.y));
                for i in 0..segs {
                    let v0 = &p.vertices[i];
                    let v1 = &p.vertices[(i + 1) % n];
                    let p0 = ocs_xy(p.normal.z, v0.location.x, v0.location.y);
                    let p1 = ocs_xy(p.normal.z, v1.location.x, v1.location.y);
                    append_bulge_arc(&mut pts, p0, p1, v0.bulge * b_sign, px_scale);
                }
                let wpts: Vec<(f64, f64)> = pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                self.emit_stroke_path(&layer, &wpts, closed, rgb, lw_mul, dash.as_deref(), alpha_u8, None);
            }
            EntityType::Polyline3D(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let wpts: Vec<(f64, f64)> = p
                    .vertices
                    .iter()
                    .map(|v| mat.apply(v.position.x, v.position.y))
                    .collect();
                self.emit_stroke_path(
                    &layer,
                    &wpts,
                    p.flags.closed,
                    rgb,
                    lw_mul,
                    dash.as_deref(),
                    alpha_u8,
                    None,
                );
            }
            EntityType::Polyline(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let wpts: Vec<(f64, f64)> = p
                    .vertices
                    .iter()
                    .map(|v| mat.apply(v.location.x, v.location.y))
                    .collect();
                self.emit_stroke_path(
                    &layer,
                    &wpts,
                    p.flags.is_closed(),
                    rgb,
                    lw_mul,
                    dash.as_deref(),
                    alpha_u8,
                    None,
                );
            }
            EntityType::Circle(ci) => {
                let r = ci.radius.abs();
                let r_px = r * px_scale;
                if (self.mega_guard || self.subpixel_cull) && r_px < 0.25 {
                    return;
                }
                let (cx, cy) = ocs_xy(ci.normal.z, ci.center.x, ci.center.y);
                let sx = mat.a.hypot(mat.c);
                let sy = mat.b.hypot(mat.d);
                let dot_ab = mat.a * mat.b + mat.c * mat.d;
                if (sx - sy).abs() < 1e-6 && dot_ab.abs() < 1e-6 {
                    let (wx, wy) = mat.apply(cx, cy);
                    let (px, py) = self.vp.to_px(wx, wy);
                    let rp = r * sx * self.vp.scale;
                    let wf = self.vp.width as f64;
                    let hf = self.vp.height as f64;
                    if px + rp < -32.0 || px - rp > wf + 32.0 || py + rp < -32.0 || py - rp > hf + 32.0 {
                        return;
                    }
                    let hex = fmt_hex(rgb);
                    let sw = (self.base_stroke_w * lw_mul).max(0.45);
                    let dash_attr = Self::fmt_dash_attr(dash.as_deref());
                    let op_attr = if alpha_u8 < 255 {
                        format!(" stroke-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
                    } else {
                        String::new()
                    };
                    let clip_attr = self.fmt_clip_attr(None);
                    let elem = format!(
                        "  <circle cx=\"{}\" cy=\"{}\" r=\"{}\" stroke=\"{hex}\" stroke-width=\"{sw:.2}\"{dash_attr}{op_attr}{clip_attr}/>\n",
                        fmt_coord(px),
                        fmt_coord(py),
                        fmt_coord(rp),
                    );
                    self.layer_buf_mut(&layer).push_str(&elem);
                    self.elements_written += 1;
                } else {
                    let steps = ((r_px * TAU / 3.0).ceil() as usize).clamp(12, 72);
                    let mut pts = Vec::with_capacity(steps);
                    for s in 0..steps {
                        let a = TAU * (s as f64) / (steps as f64);
                        pts.push(mat.apply(cx + r * a.cos(), cy + r * a.sin()));
                    }
                    self.emit_stroke_path(&layer, &pts, true, rgb, lw_mul, dash.as_deref(), alpha_u8, None);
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
                if (self.mega_guard || self.subpixel_cull) && arc_px < 0.25 {
                    return;
                }
                let steps = ((arc_px / 3.0).ceil() as usize).clamp(6, 64);
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let a = ar.start_angle + sweep * (s as f64) / (steps as f64);
                    let (ox, oy) = ocs_xy(
                        ar.normal.z,
                        ar.center.x + r * a.cos(),
                        ar.center.y + r * a.sin(),
                    );
                    pts.push(mat.apply(ox, oy));
                }
                self.emit_stroke_path(&layer, &pts, false, rgb, lw_mul, dash.as_deref(), alpha_u8, None);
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
                let arc_px = a_len * sweep * px_scale;
                if (self.mega_guard || self.subpixel_cull) && arc_px < 0.25 {
                    return;
                }
                let steps = ((arc_px / 3.0).ceil() as usize).clamp(12, 72);
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let t = el.start_parameter + sweep * (s as f64) / (steps as f64);
                    let lx = a_len * t.cos();
                    let ly = b_len * t.sin();
                    let wx = el.center.x + lx * cr - ly * sr;
                    let wy = el.center.y + lx * sr + ly * cr;
                    pts.push(mat.apply(wx, wy));
                }
                self.emit_stroke_path(
                    &layer,
                    &pts,
                    (sweep - TAU).abs() < 1e-3,
                    rgb,
                    lw_mul,
                    dash.as_deref(),
                    alpha_u8,
                    None,
                );
            }
            EntityType::Spline(sp) => {
                let eval_pts = eval_spline_2d(sp);
                if eval_pts.len() >= 2 {
                    let wpts: Vec<(f64, f64)> =
                        eval_pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                    self.emit_stroke_path(&layer, &wpts, false, rgb, lw_mul, dash.as_deref(), alpha_u8, None);
                }
            }
            EntityType::MLine(ml) => {
                if ml.vertices.len() >= 2 {
                    let wpts: Vec<(f64, f64)> = ml
                        .vertices
                        .iter()
                        .map(|v| mat.apply(v.position.x, v.position.y))
                        .collect();
                    self.emit_stroke_path(
                        &layer,
                        &wpts,
                        (ml.flags.bits() & 2) != 0,
                        rgb,
                        lw_mul,
                        dash.as_deref(),
                        alpha_u8,
                        None,
                    );
                }
            }
            EntityType::Solid(so) => {
                // AutoCAD SOLID uses bow-tie order: 1, 2, 4, 3
                let fill_rgb = self.lut.resolve_fill(c.color, &layer, self.layer_states, parent_rgb);
                let p0 = ocs_xy(so.normal.z, so.first_corner.x, so.first_corner.y);
                let p1 = ocs_xy(so.normal.z, so.second_corner.x, so.second_corner.y);
                let p2 = ocs_xy(so.normal.z, so.fourth_corner.x, so.fourth_corner.y);
                let p3 = ocs_xy(so.normal.z, so.third_corner.x, so.third_corner.y);
                let quad = vec![
                    mat.apply(p0.0, p0.1),
                    mat.apply(p1.0, p1.1),
                    mat.apply(p2.0, p2.1),
                    mat.apply(p3.0, p3.1),
                ];
                self.emit_fill_polys(&layer, &[quad], fill_rgb, alpha_u8, true);
            }
            EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_)
            | EntityType::Face3D(_) => {
                let edges = collect_mesh_wireframe_edges(e);
                self.emit_stroke_edges(&layer, &edges, mat, rgb, lw_mul, dash.as_deref(), alpha_u8);
            }
            EntityType::Hatch(h) => {
                if (self.mega_guard || self.subpixel_cull) && h.paths.len() > 2048 {
                    return;
                }
                let mut loops: Vec<Vec<(f64, f64)>> = Vec::new();
                let mut ocs_xmin = f64::INFINITY;
                let mut ocs_ymin = f64::INFINITY;
                let mut ocs_xmax = f64::NEG_INFINITY;
                let mut ocs_ymax = f64::NEG_INFINITY;
                let mut push_ocs = |lx: f64, ly: f64, pts: &mut Vec<(f64, f64)>| {
                    ocs_xmin = ocs_xmin.min(lx);
                    ocs_ymin = ocs_ymin.min(ly);
                    ocs_xmax = ocs_xmax.max(lx);
                    ocs_ymax = ocs_ymax.max(ly);
                    let (ox, oy) = ocs_xy(h.normal.z, lx, ly);
                    pts.push(mat.apply(ox, oy));
                };
                for path in h.paths.iter().take(2048) {
                    let mut pts: Vec<(f64, f64)> = Vec::new();
                    for edge in &path.edges {
                        match edge {
                            BoundaryEdge::Line(le) => {
                                if pts.is_empty() {
                                    push_ocs(le.start.x, le.start.y, &mut pts);
                                }
                                push_ocs(le.end.x, le.end.y, &mut pts);
                            }
                            BoundaryEdge::Polyline(pe) => {
                                let n = pe.vertices.len();
                                if n >= 2 {
                                    let segs = if pe.is_closed { n } else { n - 1 };
                                    let mut local = Vec::with_capacity(n + 4);
                                    local.push((pe.vertices[0].x, pe.vertices[0].y));
                                    for i in 0..segs {
                                        let v0 = &pe.vertices[i];
                                        let v1 = &pe.vertices[(i + 1) % n];
                                        append_bulge_arc(
                                            &mut local,
                                            (v0.x, v0.y),
                                            (v1.x, v1.y),
                                            v0.z,
                                            px_scale,
                                        );
                                    }
                                    for (lx, ly) in local {
                                        push_ocs(lx, ly, &mut pts);
                                    }
                                }
                            }
                            BoundaryEdge::CircularArc(ca) => {
                                let mut sweep = (ca.end_angle - ca.start_angle).rem_euclid(TAU);
                                if sweep < 1e-6 {
                                    sweep = TAU;
                                }
                                let steps = ((sweep * 8.0).ceil() as usize).clamp(3, 24);
                                for s in 0..=steps {
                                    let a = if ca.counter_clockwise {
                                        ca.start_angle + sweep * (s as f64) / (steps as f64)
                                    } else {
                                        -ca.start_angle - sweep * (s as f64) / (steps as f64)
                                    };
                                    push_ocs(
                                        ca.center.x + ca.radius * a.cos(),
                                        ca.center.y + ca.radius * a.sin(),
                                        &mut pts,
                                    );
                                }
                            }
                            BoundaryEdge::EllipticArc(ea) => {
                                let a_len = ea.major_axis_endpoint.x.hypot(ea.major_axis_endpoint.y);
                                if a_len > 1e-9 {
                                    let b_len = a_len * ea.minor_axis_ratio.abs();
                                    let rot = ea.major_axis_endpoint.y.atan2(ea.major_axis_endpoint.x);
                                    let (cr, sr) = (rot.cos(), rot.sin());
                                    let mut sweep = (ea.end_angle - ea.start_angle).rem_euclid(TAU);
                                    if sweep < 1e-6 {
                                        sweep = TAU;
                                    }
                                    let steps = ((sweep * 8.0).ceil() as usize).clamp(4, 24);
                                    for s in 0..=steps {
                                        let t = if ea.counter_clockwise {
                                            ea.start_angle + sweep * (s as f64) / (steps as f64)
                                        } else {
                                            -ea.start_angle - sweep * (s as f64) / (steps as f64)
                                        };
                                        let ex = a_len * t.cos();
                                        let ey = b_len * t.sin();
                                        push_ocs(
                                            ea.center.x + ex * cr - ey * sr,
                                            ea.center.y + ex * sr + ey * cr,
                                            &mut pts,
                                        );
                                    }
                                }
                            }
                            BoundaryEdge::Spline(se) => {
                                for cp in &se.control_points {
                                    push_ocs(cp.x, cp.y, &mut pts);
                                }
                            }
                        }
                    }
                    if pts.len() >= 3 {
                        loops.push(pts);
                    }
                }
                if !loops.is_empty() {
                    let even_odd = !matches!(h.style, HatchStyleType::Ignore);
                    if h.is_solid || h.gradient_color.enabled {
                        let fill_rgb = if h.gradient_color.enabled && !h.gradient_color.colors.is_empty() {
                            self.lut.resolve_fill(
                                h.gradient_color.colors[0].color,
                                &layer,
                                self.layer_states,
                                parent_rgb,
                            )
                        } else {
                            self.lut.resolve_fill(c.color, &layer, self.layer_states, parent_rgb)
                        };
                        self.emit_fill_polys(&layer, &loops, fill_rgb, alpha_u8, even_odd);
                    } else if let Some(pat_segs) = generate_hatch_pattern_segments(
                        h,
                        (ocs_xmin, ocs_ymin, ocs_xmax, ocs_ymax),
                        px_scale,
                        if self.mega_guard { 800 } else { 3500 },
                    ) {
                        let mut clip_d = String::new();
                        for pts in &loops {
                            if pts.len() < 3 {
                                continue;
                            }
                            let (x0, y0) = self.vp.to_px(pts[0].0, pts[0].1);
                            if !x0.is_finite() || !y0.is_finite() {
                                continue;
                            }
                            let _ = write!(clip_d, "M{} {}", fmt_coord(x0), fmt_coord(y0));
                            for &(wx, wy) in &pts[1..pts.len().min(65536)] {
                                let (px, py) = self.vp.to_px(wx, wy);
                                if px.is_finite() && py.is_finite() {
                                    let _ = write!(clip_d, " L{} {}", fmt_coord(px), fmt_coord(py));
                                }
                            }
                            clip_d.push_str("Z ");
                        }
                        if !clip_d.is_empty() {
                            self.clip_seq += 1;
                            let cid = format!("hc_{}", self.clip_seq);
                            let rule = if even_odd { " clip-rule=\"evenodd\"" } else { "" };
                            let _ = writeln!(
                                self.defs_buf,
                                "  <clipPath id=\"{cid}\"><path d=\"{}\"{rule}/></clipPath>",
                                clip_d.trim_end()
                            );
                            let mut ld = String::with_capacity(pat_segs.len().min(2048) * 20);
                            let mut any_l = false;
                            for ((x0, y0), (x1, y1)) in pat_segs {
                                let (ox0, oy0) = ocs_xy(h.normal.z, x0, y0);
                                let (ox1, oy1) = ocs_xy(h.normal.z, x1, y1);
                                let (wx0, wy0) = mat.apply(ox0, oy0);
                                let (wx1, wy1) = mat.apply(ox1, oy1);
                                let (px0, py0) = self.vp.to_px(wx0, wy0);
                                let (px1, py1) = self.vp.to_px(wx1, wy1);
                                if px0.is_finite() && py0.is_finite() && px1.is_finite() && py1.is_finite() {
                                    let _ = write!(
                                        ld,
                                        "M{} {} L{} {} ",
                                        fmt_coord(px0),
                                        fmt_coord(py0),
                                        fmt_coord(px1),
                                        fmt_coord(py1)
                                    );
                                    any_l = true;
                                }
                            }
                            if any_l {
                                let hex = fmt_hex(rgb);
                                let sw = (self.base_stroke_w * 0.62).max(0.45);
                                let op_attr = if alpha_u8 < 255 {
                                    format!(" stroke-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
                                } else {
                                    String::new()
                                };
                                let elem = format!(
                                    "  <path d=\"{}\" stroke=\"{hex}\" stroke-width=\"{sw:.2}\"{op_attr} clip-path=\"url(#{cid})\"/>\n",
                                    ld.trim_end()
                                );
                                self.layer_buf_mut(&layer).push_str(&elem);
                                self.elements_written += 1;
                            }
                        }
                    } else {
                        self.emit_fill_polys(&layer, &loops, rgb, 36, even_odd);
                    }
                }
            }
            EntityType::Leader(ld) => {
                if ld.vertices.len() >= 2 {
                    let wpts: Vec<(f64, f64)> = ld
                        .vertices
                        .iter()
                        .map(|v| {
                            let (ox, oy) = ocs_xy(ld.normal.z, v.x, v.y);
                            mat.apply(ox, oy)
                        })
                        .collect();
                    self.emit_stroke_path(&layer, &wpts, false, rgb, 1.0, None, alpha_u8, None);
                }
            }
            EntityType::MultiLeader(ml) => {
                for root in &ml.context.leader_roots {
                    let conn = mat.apply(root.connection_point.x, root.connection_point.y);
                    for line in &root.lines {
                        let mut wpts: Vec<(f64, f64)> =
                            line.points.iter().map(|p| mat.apply(p.x, p.y)).collect();
                        if !wpts.is_empty() {
                            let last = wpts[wpts.len() - 1];
                            if (last.0 - conn.0).hypot(last.1 - conn.1) > 1e-6 {
                                wpts.push(conn);
                            }
                            if wpts.len() >= 2 {
                                self.emit_stroke_path(&layer, &wpts, false, rgb, 1.0, None, alpha_u8, None);
                                let tip = wpts[0];
                                let nxt = wpts[1];
                                let dx = nxt.0 - tip.0;
                                let dy = nxt.1 - tip.1;
                                let d = dx.hypot(dy);
                                if d > 1e-6 {
                                    let alen = (5.0 / self.vp.scale.max(1e-9)).min(d * 0.35);
                                    let ux = dx / d;
                                    let uy = dy / d;
                                    let px = -uy;
                                    let py = ux;
                                    let bx = tip.0 + ux * alen;
                                    let by = tip.1 + uy * alen;
                                    let aw = alen * 0.32;
                                    self.emit_fill_polys(
                                        &layer,
                                        &[vec![
                                            tip,
                                            (bx + px * aw, by + py * aw),
                                            (bx - px * aw, by - py * aw),
                                        ]],
                                        rgb,
                                        255,
                                        true,
                                    );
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
                        self.emit_stroke_path(&layer, &[conn, end], false, rgb, 1.0, None, alpha_u8, None);
                    }
                }
                let txt = strip_mtext_formatting(&ml.context.text_string);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(ml.context.text_location.x, ml.context.text_location.y);
                    self.emit_svg_text(
                        &layer,
                        &txt,
                        wx,
                        wy,
                        ml.context.text_height * mat.scale_est(),
                        mat_rot,
                        0.0,
                        0.5,
                        false,
                        rgb,
                        alpha_u8,
                    );
                }
            }
            EntityType::Dimension(d) => {
                let base = d.base();
                if !base.block_name.is_empty() && self.doc.block_records.get(&base.block_name).is_some() {
                    self.draw_block(&base.block_name, mat, rgb, &lt_name, &layer, depth, stack);
                } else {
                    let ov = decode_cad_text_rs(&base.text).trim().to_string();
                    let m = d.measurement();
                    let shown = if m.is_finite() {
                        format_dim_override_text(&ov, m)
                    } else if !ov.is_empty() && ov != "<>" {
                        ov
                    } else {
                        String::new()
                    };
                    if !shown.is_empty() {
                        let (wx, wy) = mat.apply(base.text_middle_point.x, base.text_middle_point.y);
                        let eff_rot = effective_text_rot(base.text_rotation, base.normal.z, &mat);
                        self.emit_svg_text(
                            &layer,
                            &shown,
                            wx,
                            wy,
                            2.5 * mat.scale_est(),
                            eff_rot,
                            0.5,
                            0.5,
                            false,
                            rgb,
                            alpha_u8,
                        );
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
                    self.draw_block(&tb.block_name, tmat, rgb, &lt_name, &layer, depth, stack);
                } else if let Some(layout) = MergedTableLayout::from_table(tb) {
                    for (x0, x1, y) in layout.horiz_segments() {
                        self.emit_stroke_path(
                            &layer,
                            &[mat.apply(x0, y), mat.apply(x1, y)],
                            false,
                            rgb,
                            0.85,
                            None,
                            alpha_u8,
                            None,
                        );
                    }
                    for (x, y0, y1) in layout.vert_segments() {
                        self.emit_stroke_path(
                            &layer,
                            &[mat.apply(x, y0), mat.apply(x, y1)],
                            false,
                            rgb,
                            0.85,
                            None,
                            alpha_u8,
                            None,
                        );
                    }
                    let base_ch = layout.base_text_height(tb);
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
                                let (eff_ch, wrapped) = fit_table_cell_lines(&ctxt, cw, rh, base_ch, 0.80);
                                let line_step = eff_ch * 1.24;
                                let n_l = wrapped.len() as f64;
                                for (li, line) in wrapped.iter().enumerate() {
                                    let dy = ((n_l - 1.0) * 0.5 - (li as f64)) * line_step;
                                    let (wx, wy) = mat.apply(cx, cy + dy);
                                    self.emit_svg_text(
                                        &layer,
                                        line,
                                        wx,
                                        wy,
                                        eff_ch * mat.scale_est(),
                                        mat_rot,
                                        0.5,
                                        0.5,
                                        false,
                                        rgb,
                                        alpha_u8,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            EntityType::Text(t) => {
                let underlined = cad_text_has_underline(&t.value);
                let font_name = self.style_font_name(&t.style);
                let txt = decode_cad_text_with_font_rs(&t.value, font_name).trim().to_string();
                if !txt.is_empty() {
                    let v_align_default = match t.vertical_alignment {
                        TextVerticalAlignment::Top => 1.0f32,
                        TextVerticalAlignment::Middle => 0.5f32,
                        _ => 0.0f32,
                    };
                    let (_base_wf, eff_h) = resolve_style_wf_h(
                        &self.text_styles,
                        &t.style,
                        Some(t.width_factor),
                        t.height,
                        0.88,
                    );
                    let (align_x, align_y) = match t.horizontal_alignment {
                        TextHorizontalAlignment::Center => (0.5f32, v_align_default),
                        TextHorizontalAlignment::Middle => (0.5f32, 0.5f32),
                        TextHorizontalAlignment::Right => (1.0f32, v_align_default),
                        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
                            (0.0f32, v_align_default)
                        }
                        _ => (0.0f32, v_align_default),
                    };
                    let (ox, oy) = text_anchor_ocs(t);
                    let (wx, wy) = mat.apply(ox, oy);
                    let eff_rot = effective_text_rot(t.rotation, t.normal.z, &mat);
                    self.emit_svg_text(
                        &layer,
                        &txt,
                        wx,
                        wy,
                        eff_h * mat.scale_est(),
                        eff_rot,
                        align_x,
                        align_y,
                        underlined,
                        rgb,
                        alpha_u8,
                    );
                }
            }
            EntityType::MText(m) => {
                let underlined = cad_text_has_underline(&m.value);
                let font_name = self.style_font_name(&m.style);
                let raw = decode_cad_text_with_font_rs(&m.value, font_name);
                let (base_wf, base_h) = resolve_style_wf_h(&self.text_styles, &m.style, None, m.height, 0.78);
                let (h_eff, wf) = parse_mtext_leading_hw(&raw, base_h, base_wf);
                let mtext_rgb = if let Some(aci) = extract_mtext_inline_aci(&raw) {
                    let oc = match aci {
                        0 => acadrust::types::Color::ByBlock,
                        256 => acadrust::types::Color::ByLayer,
                        idx => acadrust::types::Color::from_index(idx),
                    };
                    self.lut.resolve(oc, &layer, self.layer_states, parent_rgb)
                } else {
                    rgb
                };

                let mut lines: Vec<String> = Vec::new();
                let rect_w = m.rectangle_width;
                for part in raw.replace("\\p", "\\P").split("\\P") {
                    let clean = strip_mtext_formatting_with_font(part, font_name);
                    if clean.is_empty() {
                        continue;
                    }
                    if rect_w > 1e-3 && h_eff > 1e-6 {
                        let char_w = h_eff * wf;
                        let max_cols = ((rect_w / char_w.max(1e-6)).floor() as usize).max(2);
                        let chars: Vec<char> = clean.chars().collect();
                        if chars.len() > max_cols && chars.len() <= 4000 {
                            let mut cur = String::new();
                            let mut col_units = 0.0f64;
                            for ch in chars {
                                let cw = if matches!(ch, '²' | '³' | '¹' | '⁰' | '⁴'..='⁹' | '⁺' | '⁻') {
                                    0.42
                                } else if ch.is_ascii() {
                                    0.58
                                } else {
                                    1.00
                                };
                                if !cur.is_empty() && (col_units + cw) * char_w > rect_w * 1.03 {
                                    lines.push(cur);
                                    cur = String::new();
                                    col_units = 0.0;
                                }
                                cur.push(ch);
                                col_units += cw;
                            }
                            if !cur.is_empty() {
                                lines.push(cur);
                            }
                            continue;
                        }
                    }
                    lines.push(clean);
                }
                if lines.is_empty() {
                    return;
                }
                let lines: Vec<String> = lines.into_iter().take(48).collect();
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
                let h_world = h_eff * mat.scale_est();
                let line_step = h_eff * 1.32;
                let n_lines = lines.len() as f64;
                let cr = m.rotation.cos();
                let sr = m.rotation.sin();
                for (li, line) in lines.iter().enumerate() {
                    let local_dy = match v_mode {
                        0 => -((li as f64) + 0.5) * line_step,
                        1 => ((n_lines - 1.0) * 0.5 - (li as f64)) * line_step,
                        _ => ((n_lines - 1.0) - (li as f64) + 0.5) * line_step,
                    };
                    let lx = m.insertion_point.x - local_dy * sr;
                    let ly = m.insertion_point.y + local_dy * cr;
                    let (wx, wy) = mat.apply(lx, ly);
                    let eff_rot = effective_text_rot(m.rotation, m.normal.z, &mat);
                    self.emit_svg_text(
                        &layer,
                        line,
                        wx,
                        wy,
                        h_world,
                        eff_rot,
                        align_x,
                        0.5,
                        underlined,
                        mtext_rgb,
                        alpha_u8,
                    );
                }
            }
            EntityType::AttributeEntity(att) => {
                if att.flags.invisible {
                    return;
                }
                let underlined = cad_text_has_underline(&att.value);
                let font_name = self.style_font_name(&att.text_style);
                let txt = decode_cad_text_with_font_rs(&att.value, font_name).trim().to_string();
                if !txt.is_empty() {
                    let (_wf, eff_h) = resolve_style_wf_h(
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
                    let ap_ok = use_ap && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
                    let pt = if ap_ok { att.alignment_point } else { att.insertion_point };
                    let (ox, oy) = ocs_xy(att.normal.z, pt.x, pt.y);
                    let (wx, wy) = mat.apply(ox, oy);
                    let eff_rot = effective_text_rot(att.rotation, att.normal.z, &mat);
                    self.emit_svg_text(
                        &layer,
                        &txt,
                        wx,
                        wy,
                        eff_h * mat.scale_est(),
                        eff_rot,
                        align_x,
                        align_y,
                        underlined,
                        rgb,
                        alpha_u8,
                    );
                }
            }
            EntityType::Tolerance(tol) => {
                let txt = strip_mtext_formatting(&tol.text);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                    let rot = effective_text_rot(
                        tol.direction.y.atan2(tol.direction.x),
                        tol.normal.z,
                        &mat,
                    );
                    self.emit_svg_text(
                        &layer,
                        &txt,
                        wx,
                        wy,
                        3.0 * mat.scale_est(),
                        rot,
                        0.0,
                        0.5,
                        false,
                        rgb,
                        alpha_u8,
                    );
                }
            }
            EntityType::Point(pt) => {
                let (wx, wy) = mat.apply(pt.location.x, pt.location.y);
                let d = 1.6 / self.vp.scale.max(1e-9);
                self.emit_stroke_path(&layer, &[(wx - d, wy), (wx + d, wy)], false, rgb, 0.75, None, alpha_u8, None);
                self.emit_stroke_path(&layer, &[(wx, wy - d), (wx, wy + d)], false, rgb, 0.75, None, alpha_u8, None);
            }
            EntityType::Ray(r) => {
                let dlen = r.direction.x.hypot(r.direction.y);
                if dlen > 1e-9 {
                    let span = ((self.vp.width as f64).max(self.vp.height as f64) / self.vp.scale.max(1e-9)) * 2.0;
                    let p0 = mat.apply(r.base_point.x, r.base_point.y);
                    let p1 = mat.apply(
                        r.base_point.x + (r.direction.x / dlen) * span,
                        r.base_point.y + (r.direction.y / dlen) * span,
                    );
                    self.emit_stroke_path(&layer, &[p0, p1], false, rgb, lw_mul * 0.75, dash.as_deref(), alpha_u8, None);
                }
            }
            EntityType::XLine(xl) => {
                let dlen = xl.direction.x.hypot(xl.direction.y);
                if dlen > 1e-9 {
                    let span = ((self.vp.width as f64).max(self.vp.height as f64) / self.vp.scale.max(1e-9)) * 2.0;
                    let ux = xl.direction.x / dlen;
                    let uy = xl.direction.y / dlen;
                    let p0 = mat.apply(xl.base_point.x - ux * span, xl.base_point.y - uy * span);
                    let p1 = mat.apply(xl.base_point.x + ux * span, xl.base_point.y + uy * span);
                    self.emit_stroke_path(&layer, &[p0, p1], false, rgb, lw_mul * 0.75, dash.as_deref(), alpha_u8, None);
                }
            }
            EntityType::Wipeout(w) => {
                let verts = w.world_boundary_vertices();
                if verts.len() >= 3 {
                    let poly: Vec<(f64, f64)> = verts.iter().map(|v| mat.apply(v.x, v.y)).collect();
                    let bg_rgb = if self.lut.theme == ThemeMode::Dark {
                        (0, 0, 0)
                    } else {
                        (255, 255, 255)
                    };
                    self.emit_fill_polys(&layer, &[poly], bg_rgb, 255, true);
                }
            }
            EntityType::Insert(ins) => {
                let old_clip = self.active_clip_id.clone();
                if let Some((cx0, cy0, cx1, cy1)) =
                    resolve_insert_xclip_wcs_indexed(self.doc, &self.xclip_map, ins)
                {
                    let pts = [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)];
                    let ppts: Vec<String> = pts
                        .iter()
                        .map(|&(kx, ky)| {
                            let (wx, wy) = mat.apply(kx, ky);
                            let (sx, sy) = self.vp.to_px(wx, wy);
                            format!("{},{}", fmt_coord(sx), fmt_coord(sy))
                        })
                        .collect();
                    self.clip_seq += 1;
                    let cid = format!("xclip_{}", self.clip_seq);
                    let parent_clip_attr = old_clip
                        .as_deref()
                        .map(|p| format!(" clip-path=\"url(#{p})\""))
                        .unwrap_or_default();
                    let _ = writeln!(
                        self.defs_buf,
                        "  <clipPath id=\"{cid}\"{parent_clip_attr}><polygon points=\"{}\"/></clipPath>",
                        ppts.join(" ")
                    );
                    self.active_clip_id = Some(cid);
                }
                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                let cols = (ins.column_count.max(1) as usize).min(crate::MAX_MINSERT_GRID);
                let rows = (ins.row_count.max(1) as usize).min(crate::MAX_MINSERT_GRID);
                let cr = ins.rotation.cos();
                let sr = ins.rotation.sin();
                let eff_sx = mir * ins.x_scale();
                let eff_rot = mir * ins.rotation;
                for r in 0..rows {
                    for col in 0..cols {
                        let gx = (col as f64) * ins.column_spacing;
                        let gy = (r as f64) * ins.row_spacing;
                        let ox = mir * (ins.insert_point.x + gx * cr - gy * sr);
                        let oy = ins.insert_point.y + gx * sr + gy * cr;
                        let sub_mat =
                            mat.mul(&Mat2D::from_insert(ox, oy, eff_sx, ins.y_scale(), eff_rot));
                        self.draw_block(&ins.block_name, sub_mat, rgb, &lt_name, &layer, depth, stack);
                    }
                }
                self.active_clip_id = old_clip;
                for att in &ins.attributes {
                    if att.flags.invisible {
                        continue;
                    }
                    let underlined = cad_text_has_underline(&att.value);
                    let font_name = self.style_font_name(&att.text_style);
                    let txt = decode_cad_text_with_font_rs(&att.value, font_name).trim().to_string();
                    if !txt.is_empty() {
                        let (_wf, eff_h) = resolve_style_wf_h(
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
                            && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
                        let pt = if ap_ok { att.alignment_point } else { att.insertion_point };
                        let (ox, oy) = ocs_xy(att.normal.z, pt.x, pt.y);
                        let att_layer = if att.common.layer.is_empty() || att.common.layer == "0" {
                            &layer
                        } else {
                            &att.common.layer
                        };
                        if !self
                            .layer_states
                            .get(&att_layer.to_ascii_lowercase())
                            .map(|ls| ls.visible)
                            .unwrap_or(true)
                        {
                            continue;
                        }
                        let a_rgb =
                            self.lut
                                .resolve(att.common.color, att_layer, self.layer_states, rgb);
                        let (wx, wy) = mat.apply(ox, oy);
                        let eff_rot = effective_text_rot(att.rotation, att.normal.z, &mat);
                        self.emit_svg_text(
                            att_layer,
                            &txt,
                            wx,
                            wy,
                            eff_h * mat.scale_est(),
                            eff_rot,
                            align_x,
                            align_y,
                            underlined,
                            a_rgb,
                            transparency_to_alpha_u8(att.common.transparency),
                        );
                    }
                }
            }
            EntityType::RasterImage(img) => {
                let w_px = img.size.x;
                let h_px = img.size.y;
                if w_px.is_finite() && h_px.is_finite() && w_px > 0.0 && h_px > 0.0 {
                    let ux = img.u_vector.x * w_px;
                    let uy = img.u_vector.y * w_px;
                    let vx = img.v_vector.x * h_px;
                    let vy = img.v_vector.y * h_px;
                    let p0 = mat.apply(img.insertion_point.x, img.insertion_point.y);
                    let p1 = mat.apply(img.insertion_point.x + ux, img.insertion_point.y + uy);
                    let p2 = mat.apply(img.insertion_point.x + ux + vx, img.insertion_point.y + uy + vy);
                    let p3 = mat.apply(img.insertion_point.x + vx, img.insertion_point.y + vy);
                    self.emit_stroke_path(
                        &layer,
                        &[p0, p1, p2, p3],
                        true,
                        (138, 152, 172),
                        1.0,
                        Some(&[6.0, 4.0]),
                        255,
                        None,
                    );
                }
            }
            EntityType::Extended(_) | EntityType::Unknown(_) => {
                if let Some(pf) = extract_proxy_fallback(e) {
                    for poly in &pf.polylines {
                        if poly.len() >= 2 {
                            let wpts: Vec<(f64, f64)> =
                                poly.iter().map(|&(x, y)| mat.apply(x, y)).collect();
                            self.emit_stroke_path(
                                &layer,
                                &wpts,
                                false,
                                rgb,
                                lw_mul,
                                dash.as_deref(),
                                alpha_u8,
                                None,
                            );
                        }
                    }
                    let has_polylines = !pf.polylines.is_empty();
                    for (tx, ty, th, txt) in &pf.texts {
                        let trimmed = txt.trim();
                        if trimmed.is_empty()
                            || (has_polylines
                                && !pf.is_placeholder
                                && (trimmed.contains("(Aec")
                                    || trimmed.contains("Proxy")
                                    || trimmed.contains("AcDb")))
                        {
                            continue;
                        }
                        let (wx, wy) = mat.apply(*tx, *ty);
                        self.emit_svg_text(
                            &layer,
                            trimmed,
                            wx,
                            wy,
                            th.abs().max(0.5) * mat.scale_est(),
                            mat_rot,
                            0.0,
                            0.0,
                            false,
                            rgb,
                            alpha_u8,
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

/// Export a CAD drawing (or cropped region) as a self-contained, layer-grouped vector SVG.
#[allow(clippy::too_many_arguments)]
pub fn export_svg_rs(
    path_str: &str,
    out_svg_path: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    bbox_override: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    ctb_path: Option<&str>,
) -> Result<SvgExportOutcome, String> {
    if let Some(b) = bbox_override {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err("InvalidBBox: bbox coordinates must be finite numbers".to_string());
        }
    }
    let path = Path::new(path_str);
    let (doc, _probe, _doc_hit) = load_cached_doc(path)?;
    let layer_states = build_layer_states(&doc);
    let (raw_layout, _br_h, ents, _layouts) = resolve_active_layout(&doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(&doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
    let resolved_xrefs = resolve_xrefs_rs(&doc, path, 4);
    let xref_map: HashMap<String, &ResolvedXref> = resolved_xrefs
        .iter()
        .map(|x| (x.block_name.to_ascii_lowercase(), x))
        .collect();

    let mut vis_count = 0usize;
    let mut ps_viewports: Vec<&acadrust::entities::Viewport> = Vec::new();
    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        vis_count += 1;
        if let EntityType::Viewport(vpe) = e {
            if is_renderable_ps_viewport(vpe) {
                ps_viewports.push(vpe);
            }
        }
    }

    let xclip_map = XClipMap::from_doc(&doc);
    let target_bbox = compute_framed_bbox(
        &doc,
        &raw_layout,
        &ents,
        &layer_states,
        &blk_bboxes,
        &xclip_map,
        &xref_map,
        &ps_viewports,
        vis_count,
        cos_a,
        sin_a,
        do_rot,
        bbox_override,
    );

    let theme_mode = match theme {
        "dark" => ThemeMode::Dark,
        "bw" => ThemeMode::Bw,
        _ => ThemeMode::Light,
    };
    let ctb_map = ctb_path
        .map(|cp| parse_ctb_file(Path::new(cp)))
        .filter(|m| !m.is_empty());
    let vp = SvgViewport::new(target_bbox, max_px, ucs_deg);
    let lut = PaletteLut::new_with_ctb(theme_mode, ctb_map.as_ref());
    let (linetypes, lt_by_handle) = build_linetype_tables(&doc);
    let global_lt_scale = doc.header.linetype_scale.abs().max(1e-4);

    let mut ctx = SvgCtx {
        doc: &doc,
        layer_states: &layer_states,
        text_styles: build_text_style_map(&doc),
        text_style_fonts: build_text_style_font_map(&doc),
        xclip_map,
        xref_map,
        linetypes,
        lt_by_handle,
        global_lt_scale,
        vp: &vp,
        lut: &lut,
        vp_frozen_layers: HashSet::new(),
        active_clip_id: None,
        base_stroke_w: 0.95,
        subpixel_cull: vis_count > 60_000,
        mega_guard: vis_count > 250_000,
        defs_buf: String::new(),
        clip_seq: 0,
        layer_order: Vec::new(),
        layer_bufs: HashMap::new(),
        elements_written: 0,
        text_elements: 0,
    };

    let default_rgb = match theme_mode {
        ThemeMode::Dark => (232, 236, 242),
        _ => (22, 27, 34),
    };
    let mut stack = Vec::new();

    if !raw_layout.eq_ignore_ascii_case("Model") && !ps_viewports.is_empty() {
        let layer_name_by_handle: HashMap<Handle, String> = doc
            .layers
            .iter()
            .map(|ly| (ly.handle, ly.name.clone()))
            .collect();
        let msp_ents: Vec<&EntityType> = doc
            .block_records
            .get("*Model_Space")
            .map(|br| {
                br.entity_handles
                    .iter()
                    .filter_map(|h| doc.get_entity(*h))
                    .collect()
            })
            .unwrap_or_default();

        for vpe in &ps_viewports {
            let hw = vpe.width * 0.5;
            let hh = vpe.height * 0.5;
            let (px0, py0) = vp.to_px(vpe.center.x - hw, vpe.center.y + hh);
            let (px1, py1) = vp.to_px(vpe.center.x + hw, vpe.center.y - hh);
            let rx0 = px0.min(px1).clamp(0.0, vp.width as f64);
            let ry0 = py0.min(py1).clamp(0.0, vp.height as f64);
            let rx1 = px0.max(px1).clamp(0.0, vp.width as f64);
            let ry1 = py0.max(py1).clamp(0.0, vp.height as f64);
            if rx1 - rx0 < 1.0 || ry1 - ry0 < 1.0 {
                continue;
            }
            ctx.clip_seq += 1;
            let cid = format!("vp_clip_{}", ctx.clip_seq);
            let _ = writeln!(
                ctx.defs_buf,
                "  <clipPath id=\"{cid}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/></clipPath>",
                fmt_coord(rx0),
                fmt_coord(ry0),
                fmt_coord(rx1 - rx0),
                fmt_coord(ry1 - ry0),
            );
            ctx.active_clip_id = Some(cid);
            ctx.vp_frozen_layers.clear();
            for fh in &vpe.frozen_layers {
                if let Some(lname) = layer_name_by_handle.get(fh) {
                    ctx.vp_frozen_layers.insert(lname.to_ascii_lowercase());
                }
            }
            let vp_mat = viewport_model_to_paper_mat(vpe);
            let old_subpixel = ctx.subpixel_cull;
            let old_mega = ctx.mega_guard;
            ctx.subpixel_cull = msp_ents.len() > 60_000;
            ctx.mega_guard = msp_ents.len() > 250_000;
            for &me in &msp_ents {
                ctx.draw_entity(me, vp_mat, default_rgb, "continuous", "", 0, &mut stack);
            }
            ctx.subpixel_cull = old_subpixel;
            ctx.mega_guard = old_mega;
            ctx.active_clip_id = None;
            ctx.vp_frozen_layers.clear();
        }
    }

    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        if let Some(eb) = entity_bbox_rotated_indexed(
            &doc,
            e,
            &blk_bboxes,
            Some(&ctx.xclip_map),
            cos_a,
            sin_a,
            do_rot,
        ) {
            if !vp.box_intersects(eb) {
                continue;
            }
            if (ctx.mega_guard || ctx.subpixel_cull)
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
                && (eb.2 - eb.0) * vp.scale < 0.25
                && (eb.3 - eb.1) * vp.scale < 0.25
            {
                continue;
            }
        }
        ctx.draw_entity(e, Mat2D::identity(), default_rgb, "continuous", "", 0, &mut stack);
    }

    let bg_hex = if theme_mode == ThemeMode::Dark {
        "#000000"
    } else {
        "#ffffff"
    };
    let mut svg = String::with_capacity(4096 + ctx.elements_written * 64);
    svg.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {} {}\" width=\"{}\" height=\"{}\">",
        vp.width, vp.height, vp.width, vp.height
    );
    if !ctx.defs_buf.is_empty() {
        svg.push_str("<defs>\n");
        svg.push_str(&ctx.defs_buf);
        svg.push_str("</defs>\n");
    }
    let _ = writeln!(
        svg,
        "<rect width=\"{}\" height=\"{}\" fill=\"{bg_hex}\"/>",
        vp.width, vp.height
    );
    for layer_name in &ctx.layer_order {
        if let Some(body) = ctx.layer_bufs.get(layer_name) {
            if body.is_empty() {
                continue;
            }
            let _ = writeln!(
                svg,
                "<g data-layer=\"{}\" fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\">",
                escape_xml(layer_name)
            );
            svg.push_str(body);
            svg.push_str("</g>\n");
        }
    }
    svg.push_str("</svg>\n");

    let out_path = Path::new(out_svg_path);
    ensure_parent_dir(out_path)?;
    let byte_len = svg.len();
    fs::write(out_path, svg.as_bytes())
        .map_err(|e| format!("Failed to write SVG {}: {e}", out_path.display()))?;

    Ok(SvgExportOutcome {
        ok: true,
        out_path: out_svg_path.to_string(),
        layout: decode_cad_text_rs(&raw_layout),
        width: vp.width,
        height: vp.height,
        size_kb: ((byte_len as f64 / 1024.0) * 100.0).round() / 100.0,
        elements_written: ctx.elements_written,
        text_elements: ctx.text_elements,
        bbox: [target_bbox.0, target_bbox.1, target_bbox.2, target_bbox.3],
    })
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::render_file_ex;
    use acadrust::entities::{Circle, Insert, Line, MText, Text};
    use acadrust::tables::BlockRecord;
    use acadrust::{DxfWriter, Vector3};

    #[test]
    fn test_xml_escaping() {
        assert_eq!(
            escape_xml("A&B <tag> \"quote\" 'single'\x07"),
            "A&amp;B &lt;tag&gt; &quot;quote&quot; &apos;single&apos;"
        );
    }

    #[test]
    fn test_pixel_bbox_projection_accuracy_against_viewport_math() {
        let dir = std::env::temp_dir().join(format!("cadpeek_svg_labels_px_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dxf_path = dir.join("labels.dxf");
        let jpg_path = dir.join("labels.jpg");
        let json_path = dir.join("labels.json");

        let mut doc = CadDocument::new();

        // Block with nested TEXT
        let mut blk = BlockRecord::new("TAG_BLK");
        let blk_h = doc.allocate_handle();
        blk.handle = blk_h;
        blk.block_entity_handle = doc.allocate_handle();
        blk.block_end_handle = doc.allocate_handle();
        doc.block_records.add(blk).unwrap();

        let mut blk_txt = Text::default();
        blk_txt.value = "BLK_LABEL".to_string();
        blk_txt.insertion_point = Vector3::new(10.0, 10.0, 0.0);
        blk_txt.height = 6.0;
        blk_txt.common.owner_handle = blk_h;
        doc.add_entity(EntityType::Text(blk_txt)).unwrap();

        let mut l1 = Line::default();
        l1.start = Vector3::new(0.0, 0.0, 0.0);
        l1.end = Vector3::new(200.0, 100.0, 0.0);
        doc.add_entity(EntityType::Line(l1)).unwrap();

        let mut t1 = Text::default();
        t1.value = "ROOM-101".to_string();
        t1.insertion_point = Vector3::new(50.0, 40.0, 0.0);
        t1.height = 8.0;
        t1.width_factor = 0.85;
        doc.add_entity(EntityType::Text(t1)).unwrap();

        let mut t_out = Text::default();
        t_out.value = "OUTSIDE_CROP".to_string();
        t_out.insertion_point = Vector3::new(500.0, 500.0, 0.0);
        t_out.height = 8.0;
        doc.add_entity(EntityType::Text(t_out)).unwrap();

        let ins = Insert::new("TAG_BLK", Vector3::new(20.0, 20.0, 0.0));
        doc.add_entity(EntityType::Insert(ins)).unwrap();

        DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();

        let crop_box = (0.0, 0.0, 200.0, 100.0);
        let render_out = render_file_ex(
            dxf_path.to_str().unwrap(),
            jpg_path.to_str().unwrap(),
            "Model",
            false,
            "light",
            Some(crop_box),
            800,
            120,
            None,
            None,
            false,
        )
        .unwrap();

        let labels_out = export_labels_json_rs(
            dxf_path.to_str().unwrap(),
            json_path.to_str().unwrap(),
            "Model",
            false,
            Some(crop_box),
            render_out.width,
            render_out.height,
            render_out.bbox,
        )
        .unwrap();

        assert!(labels_out.ok);
        assert_eq!(labels_out.image_width, render_out.width);
        assert_eq!(labels_out.image_height, render_out.height);
        assert!(labels_out.labels.iter().any(|l| l.text == "ROOM-101"));
        assert!(labels_out.labels.iter().any(|l| l.text == "BLK_LABEL"));
        assert!(!labels_out.labels.iter().any(|l| l.text == "OUTSIDE_CROP"));

        // Verify exact Viewport::new margin/scale math against ROOM-101 anchor
        let vp = SvgViewport::new(crop_box, 800, 0.0);
        assert_eq!(vp.width, render_out.width);
        assert_eq!(vp.height, render_out.height);
        let (expected_px, expected_py) = vp.to_px(50.0, 40.0);
        let item = labels_out.labels.iter().find(|l| l.text == "ROOM-101").unwrap();
        // Bottom-left corner of ROOM-101 (align_x=0, align_y=0, rot=0) maps closely to (expected_px, expected_py)
        assert!(
            (item.pixel_bbox[0] - expected_px).abs() <= 2.0,
            "px0={} expected={}",
            item.pixel_bbox[0],
            expected_px
        );
        assert!(
            (item.pixel_bbox[3] - expected_py).abs() <= 2.0,
            "py1={} expected={}",
            item.pixel_bbox[3],
            expected_py
        );
        for v in item.norm_bbox {
            assert!((0.0..=1.0).contains(&v));
        }

        let json_txt = fs::read_to_string(&json_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_txt).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["label_count"], labels_out.label_count);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_export_svg_valid_layers_and_text() {
        let dir = std::env::temp_dir().join(format!("cadpeek_svg_export_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dxf_path = dir.join("sample.dxf");
        let svg_path = dir.join("sample.svg");

        let mut doc = CadDocument::new();

        let mut l1 = Line::default();
        l1.common.layer = "WALLS".to_string();
        l1.start = Vector3::new(0.0, 0.0, 0.0);
        l1.end = Vector3::new(120.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(l1)).unwrap();

        let mut ci = Circle::default();
        ci.common.layer = "WALLS".to_string();
        ci.center = Vector3::new(60.0, 40.0, 0.0);
        ci.radius = 20.0;
        doc.add_entity(EntityType::Circle(ci)).unwrap();

        let mut t = Text::default();
        t.common.layer = "ANNO & <TAGS>".to_string();
        t.value = "A&B <101>".to_string();
        t.insertion_point = Vector3::new(20.0, 30.0, 0.0);
        t.height = 6.0;
        t.rotation = 0.5;
        doc.add_entity(EntityType::Text(t)).unwrap();

        let mut m = MText::default();
        m.common.layer = "ANNO & <TAGS>".to_string();
        m.value = "NOTE_LINE".to_string();
        m.insertion_point = Vector3::new(40.0, 60.0, 0.0);
        m.height = 5.0;
        m.rectangle_width = 0.0;
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();

        DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();

        let outcome = export_svg_rs(
            dxf_path.to_str().unwrap(),
            svg_path.to_str().unwrap(),
            "Model",
            false,
            "color",
            None,
            800,
            None,
        )
        .unwrap();

        assert!(outcome.ok);
        assert!(outcome.elements_written >= 4);
        assert_eq!(outcome.text_elements, 2);

        let svg = fs::read_to_string(&svg_path).unwrap();
        assert!(svg.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(svg.contains("<rect width="));
        assert!(svg.contains("fill=\"#ffffff\""));
        assert!(svg.contains("<g data-layer=\"WALLS\" fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\">"));
        assert!(svg.contains("<g data-layer=\"ANNO &amp; &lt;TAGS&gt;\""));
        assert!(svg.contains("<circle "));
        assert!(svg.contains("<text "));
        assert!(svg.contains("A&amp;B &lt;101&gt;"));
        assert!(svg.contains("transform=\"rotate("));
        assert!(svg.trim_end().ends_with("</svg>"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_cjk_and_multiline_pixel_bbox_matches_fontdue_metrics() {
        let dir = std::env::temp_dir().join(format!("cadpeek_svg_cjk_px_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dxf_path = dir.join("cjk_labels.dxf");
        let jpg_path = dir.join("cjk_labels.jpg");
        let json_path = dir.join("cjk_labels.json");

        let mut doc = CadDocument::new();
        let mut frame = Line::default();
        frame.start = Vector3::new(0.0, 0.0, 0.0);
        frame.end = Vector3::new(400.0, 200.0, 0.0);
        doc.add_entity(EntityType::Line(frame)).unwrap();

        // 1. CJK TEXT (must not clip last ~25-30% of characters)
        let mut t_cjk = Text::default();
        t_cjk.value = "污水处理系统布置及规模一览表".to_string();
        t_cjk.insertion_point = Vector3::new(20.0, 150.0, 0.0);
        t_cjk.height = 10.0;
        t_cjk.width_factor = 0.70;
        doc.add_entity(EntityType::Text(t_cjk)).unwrap();

        // 2. Tiny TEXT clamped to min 3.0px in render.rs (0.2 * scale(2.86) * 1.28 = 0.73 < 1.5; use 0.7 -> 2.56 -> clamped to 3.0px)
        let mut t_tiny = Text::default();
        t_tiny.value = "W10".to_string();
        t_tiny.insertion_point = Vector3::new(20.0, 110.0, 0.0);
        t_tiny.height = 0.7;
        t_tiny.width_factor = 0.85;
        doc.add_entity(EntityType::Text(t_tiny)).unwrap();

        // 3. Multiline MTEXT with explicit \P and rectangle_width wrap
        let mut m_multi = MText::default();
        m_multi.value = "拌和楼生产\\P废水".to_string();
        m_multi.insertion_point = Vector3::new(20.0, 80.0, 0.0);
        m_multi.height = 8.0;
        m_multi.rectangle_width = 0.0;
        m_multi.attachment_point = AttachmentPoint::TopLeft;
        doc.add_entity(EntityType::MText(Box::new(m_multi))).unwrap();

        let mut m_wrap = MText::default();
        m_wrap.value = "三级沉淀池+混凝剂、助凝剂".to_string();
        m_wrap.insertion_point = Vector3::new(220.0, 80.0, 0.0);
        m_wrap.height = 8.0;
        m_wrap.rectangle_width = 55.0;
        m_wrap.attachment_point = AttachmentPoint::TopLeft;
        doc.add_entity(EntityType::MText(Box::new(m_wrap))).unwrap();

        DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();

        let crop_box = (0.0, 0.0, 400.0, 200.0);
        let render_out = render_file_ex(
            dxf_path.to_str().unwrap(),
            jpg_path.to_str().unwrap(),
            "Model",
            false,
            "light",
            Some(crop_box),
            1200,
            150,
            None,
            None,
            false,
        )
        .unwrap();

        let labels_out = export_labels_json_rs(
            dxf_path.to_str().unwrap(),
            json_path.to_str().unwrap(),
            "Model",
            false,
            Some(crop_box),
            render_out.width,
            render_out.height,
            render_out.bbox,
        )
        .unwrap();

        let (font_bytes, font_idx) = crate::render::load_font_bytes(None).expect("system CJK font");
        let font = fontdue::Font::from_bytes(
            font_bytes.as_slice(),
            fontdue::FontSettings {
                collection_index: font_idx,
                scale: 40.0,
                ..fontdue::FontSettings::default()
            },
        )
        .unwrap();
        let vp = SvgViewport::from_rendered(render_out.bbox, render_out.width, render_out.height, 0.0);

        // Verify CJK single-line TEXT matches fontdue advance width at quant_h = round(h * scale * 1.28)
        let cjk_item = labels_out
            .labels
            .iter()
            .find(|l| l.text == "污水处理系统布置及规模一览表")
            .unwrap();
        let px_h_cjk = ((10.0 * vp.scale * 1.28) as f32).clamp(3.0, 112.0);
        let quant_cjk = (px_h_cjk.round() as u16).clamp(3, 112) as f32;
        let expected_adv_w: f32 = cjk_item
            .text
            .chars()
            .map(|c| font.metrics(c, quant_cjk).advance_width * 0.70)
            .sum();
        let actual_w = (cjk_item.pixel_bbox[2] - cjk_item.pixel_bbox[0]) as f32;
        assert!(
            actual_w >= expected_adv_w - 0.5,
            "CJK bbox width {actual_w} < fontdue advance {expected_adv_w}"
        );
        assert!(
            actual_w <= expected_adv_w + 6.0,
            "CJK bbox width {actual_w} unexpectedly bloated vs {expected_adv_w}"
        );

        // Verify tiny text W10 respects 3.0px min clamp in render.rs
        let tiny_item = labels_out.labels.iter().find(|l| l.text == "W10").unwrap();
        let tiny_adv: f32 = "W10"
            .chars()
            .map(|c| font.metrics(c, 3.0).advance_width * 0.85)
            .sum();
        let tiny_w = (tiny_item.pixel_bbox[2] - tiny_item.pixel_bbox[0]) as f32;
        assert!(
            tiny_w >= tiny_adv - 0.5,
            "Tiny clamped bbox width {tiny_w} < 3px fontdue advance {tiny_adv}"
        );

        // Verify multiline MTEXT spans >= 2 lines vertically
        let multi_item = labels_out
            .labels
            .iter()
            .find(|l| l.text.contains("拌和楼生产"))
            .unwrap();
        let multi_h = multi_item.pixel_bbox[3] - multi_item.pixel_bbox[1];
        assert!(
            multi_h > (8.0 * vp.scale * 1.6),
            "Multiline MTEXT height {multi_h} too small for 2 lines"
        );

        // Verify wrapped CJK MTEXT covers full line width under fontdue 1.28x cap scaling
        let wrap_item = labels_out
            .labels
            .iter()
            .find(|l| l.text.contains("三级沉淀池"))
            .unwrap();
        let wrap_w = (wrap_item.pixel_bbox[2] - wrap_item.pixel_bbox[0]) as f32;
        let px_h_wrap = ((8.0 * vp.scale * 1.28) as f32).clamp(3.0, 112.0);
        let q_wrap = (px_h_wrap.round() as u16).clamp(3, 112) as f32;
        let wrapped_lines = wrap_mtext_lines("三级沉淀池+混凝剂、助凝剂", 8.0, 0.78, 55.0);
        assert!(wrapped_lines.len() >= 2);
        let max_line_adv = wrapped_lines
            .iter()
            .map(|line| {
                line.chars()
                    .map(|c| font.metrics(c, q_wrap).advance_width * 0.78)
                    .sum::<f32>()
            })
            .fold(0.0f32, f32::max);
        assert!(
            wrap_w >= max_line_adv - 0.5,
            "Wrapped MTEXT width {wrap_w} < max wrapped line fontdue advance {max_line_adv}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
