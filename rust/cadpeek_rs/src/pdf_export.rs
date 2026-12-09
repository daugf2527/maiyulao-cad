//! Pure-Rust Vector PDF exporter powered by `krilla 0.8`.
//!
//! Exports CAD drawings directly from `acadrust::CadDocument` to crisp vector PDFs
//! with zero Python / PyMuPDF / ODA / Cairo dependencies:
//! - True vector strokes, arcs, splines, dashed/center/phantom linetypes, EvenOdd hatch fills
//! - Automatic CJK OpenType/TTC font subsetting + `ToUnicode` CMap (searchable Chinese text)
//! - Native PaperSpace `VIEWPORT` clipping via PDF clip paths
//! - Multi-page `--layout all` and multi-frame batch PDF export
//! - Optional `.ctb` plot-style color & lineweight overrides + CAD coordinate ruler

use crate::ctb::{parse_ctb_file, CtbMap};
use crate::hatch_table::{
    build_var_width_quads, extract_mtext_inline_aci, fit_table_cell_lines,
    generate_hatch_pattern_segments, MergedTableLayout,
};
use crate::render::{
    build_linetype_tables, build_text_style_font_map, effective_text_rot, elems_to_dash_vec,
    is_renderable_ps_viewport, load_cached_doc, load_font_bytes, name_fallback_dash_px,
    transparency_to_alpha_f32, viewport_model_to_paper_mat, Mat2D, PaletteLut, ThemeMode,
};
use crate::{
    build_layer_states, build_text_style_map, cad_text_has_underline, collect_layouts,
    compute_block_bboxes, compute_smart_bbox_rs, decode_cad_text_rs, decode_cad_text_with_font_rs,
    detect_ucs_deg, entity_bbox_rotated_indexed, entity_is_visible,
    expand_insert_boxes_for_smart_bbox, format_dim_override_text, layout_entities, ocs_xy,
    parse_mtext_leading_hw, resolve_active_layout, resolve_insert_xclip_wcs_indexed,
    resolve_style_wf_h, resolve_table_cell_text, rot_xy, strip_mtext_formatting,
    strip_mtext_formatting_with_font, text_anchor_ocs, LayerState, XClipMap,
};
use acadrust::entities::attribute_definition::{HorizontalAlignment as AttHAlign, VerticalAlignment as AttVAlign};
use acadrust::entities::hatch::{BoundaryEdge, HatchStyleType};
use acadrust::entities::mtext::AttachmentPoint;
use acadrust::entities::text::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::{CadDocument, Color, EntityType, Handle, LineWeight};
use krilla::color::rgb;
use krilla::geom::{PathBuilder, Point, Rect, Transform};
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, Stroke, StrokeDash};
use krilla::surface::Surface;
use krilla::text::{Font as KrillaFont, TextDirection};
use krilla::Document;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

static KRILLA_FONT_CACHE: OnceLock<Mutex<HashMap<String, KrillaFont>>> = OnceLock::new();

pub fn clear_krilla_font_cache() {
    if let Some(m) = KRILLA_FONT_CACHE.get() {
        if let Ok(mut g) = m.lock() {
            g.clear();
        }
    }
}

pub(crate) fn load_krilla_font(custom_path: Option<&str>) -> Option<KrillaFont> {
    let key = custom_path.unwrap_or("__default__").to_string();
    let cache = KRILLA_FONT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some(f) = g.get(&key) {
            return Some(f.clone());
        }
    }
    let (bytes, idx) = load_font_bytes(custom_path)?;
    let font = KrillaFont::new(bytes.clone().into(), idx)
        .or_else(|| KrillaFont::new(bytes.into(), 0))?;
    if let Ok(mut g) = cache.lock() {
        g.insert(key, font.clone());
    }
    Some(font)
}

#[derive(Serialize, Clone)]
pub struct PdfPageInfo {
    pub layout: String,
    pub label: String,
    pub width_pt: f32,
    pub height_pt: f32,
    pub bbox: [f64; 4],
    pub visible_entities: usize,
    pub drawn_primitives: usize,
    pub text_drawn: usize,
}

#[derive(Serialize, Clone)]
pub struct PdfExportOutcome {
    pub ok: bool,
    pub out_path: String,
    pub pages: Vec<PdfPageInfo>,
    pub total_pages: usize,
    pub size_kb: f64,
    pub doc_cache_hit: bool,
}

#[derive(Clone, Copy)]
struct PdfViewport {
    xmin: f64,
    ymin: f64,
    xmax: f64,
    ymax: f64,
    scale: f64,
    pad: f64,
    width_pt: f32,
    height_pt: f32,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
}

impl PdfViewport {
    fn from_bbox(
        bbox: (f64, f64, f64, f64),
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
    ) -> Self {
        let mut dx = (bbox.2 - bbox.0).abs();
        let mut dy = (bbox.3 - bbox.1).abs();
        if dx < 1e-6 {
            dx = 1.0;
        }
        if dy < 1e-6 {
            dy = 1.0;
        }
        // A3 points: 420mm x 297mm = 1190.55 x 841.89 pt
        let (page_w, page_h) = if dy > dx * 1.15 {
            (841.89_f32, 1190.55_f32)
        } else {
            (1190.55_f32, 841.89_f32)
        };
        let pad = 22.0_f64;
        let inner_w = (page_w as f64 - 2.0 * pad).max(100.0);
        let inner_h = (page_h as f64 - 2.0 * pad).max(100.0);
        let scale = (inner_w / dx).min(inner_h / dy);
        // Center drawing on page
        let used_w = dx * scale;
        let used_h = dy * scale;
        let eff_pad_x = (page_w as f64 - used_w) * 0.5;
        let eff_pad_y = (page_h as f64 - used_h) * 0.5;
        Self {
            xmin: bbox.0 - (eff_pad_x - pad) / scale,
            ymin: bbox.1 - (eff_pad_y - pad) / scale,
            xmax: bbox.2 + (eff_pad_x - pad) / scale,
            ymax: bbox.3 + (eff_pad_y - pad) / scale,
            scale,
            pad,
            width_pt: page_w,
            height_pt: page_h,
            do_rot,
            cos_a,
            sin_a,
        }
    }

    #[inline]
    fn world_to_pt(&self, wx: f64, wy: f64) -> (f32, f32) {
        let (rx, ry) = if self.do_rot {
            rot_xy(wx, wy, self.cos_a, self.sin_a)
        } else {
            (wx, wy)
        };
        let px = self.pad + (rx - self.xmin) * self.scale;
        let py = (self.height_pt as f64) - self.pad - (ry - self.ymin) * self.scale;
        (px.clamp(-5000.0, 15000.0) as f32, py.clamp(-5000.0, 15000.0) as f32)
    }

    #[inline]
    fn box_intersects(&self, b: (f64, f64, f64, f64)) -> bool {
        let margin = 8.0 / self.scale.max(1e-9);
        !(b.2 < self.xmin - margin
            || b.0 > self.xmax + margin
            || b.3 < self.ymin - margin
            || b.1 > self.ymax + margin)
    }
}

fn strip_mtext_multiline(raw: &str, font_name: &str) -> String {
    let sentinel = "\x1F";
    let with_mark = raw.replace("\\P", sentinel).replace("\\p", sentinel);
    with_mark
        .split(sentinel)
        .map(|seg| strip_mtext_formatting_with_font(seg, font_name))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn append_bulge_arc_pdf(
    pb: &mut PathBuilder,
    vp: &PdfViewport,
    mat: Mat2D,
    p0: (f64, f64),
    p1: (f64, f64),
    bulge: f64,
) {
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let chord = dx.hypot(dy);
    if chord < 1e-9 || bulge.abs() < 1e-6 {
        let (wx, wy) = mat.apply(p1.0, p1.1);
        let (x, y) = vp.world_to_pt(wx, wy);
        pb.line_to(x, y);
        return;
    }
    let theta = 4.0 * bulge.atan();
    let half_theta = theta * 0.5;
    let sin_half = half_theta.sin();
    if sin_half.abs() < 1e-9 {
        let (wx, wy) = mat.apply(p1.0, p1.1);
        let (x, y) = vp.world_to_pt(wx, wy);
        pb.line_to(x, y);
        return;
    }
    let r = (chord * 0.5) / sin_half.abs();
    let d = (chord * 0.5) / half_theta.tan();
    let mx = 0.5 * (p0.0 + p1.0);
    let my = 0.5 * (p0.1 + p1.1);
    let nx = -dy / chord;
    let ny = dx / chord;
    let cx = mx + nx * d;
    let cy = my + ny * d;
    let a0 = (p0.1 - cy).atan2(p0.0 - cx);
    let steps = ((theta.abs() * 14.0).ceil() as usize).clamp(4, 48);
    for i in 1..=steps {
        let a = a0 + theta * (i as f64 / steps as f64);
        let (wx, wy) = mat.apply(cx + r * a.cos(), cy + r * a.sin());
        let (x, y) = vp.world_to_pt(wx, wy);
        pb.line_to(x, y);
    }
}

struct PdfCtx<'a, 'b> {
    doc: &'a CadDocument,
    layer_states: &'a HashMap<String, LayerState>,
    text_styles: HashMap<String, (f64, f64)>,
    text_style_fonts: HashMap<String, (String, String)>,
    xclip_map: &'a XClipMap,
    lt_dashes: HashMap<String, Vec<f64>>,
    lt_by_handle: HashMap<Handle, String>,
    ltscale_global: f64,
    lut: PaletteLut,
    vp: PdfViewport,
    surface: &'b mut Surface<'a>,
    font: Option<KrillaFont>,
    base_lw: f32,
    skip_hatch: bool,
    subpixel_cull: bool,
    vp_frozen_layers: HashSet<String>,
    drawn: usize,
    text_drawn: usize,
}

impl<'a, 'b> PdfCtx<'a, 'b> {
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

    #[inline]
    fn resolve_color(&self, e: &EntityType, eff_layer: &str, parent_rgb: [u8; 3]) -> [u8; 3] {
        let c = e.common();
        let (r, g, b) = self.lut.resolve(
            c.color,
            eff_layer,
            self.layer_states,
            (parent_rgb[0], parent_rgb[1], parent_rgb[2]),
        );
        [r, g, b]
    }

    #[inline]
    fn resolve_fill_color(&self, color: Color, eff_layer: &str, parent_rgb: [u8; 3]) -> [u8; 3] {
        let (r, g, b) = self.lut.resolve_fill(
            color,
            eff_layer,
            self.layer_states,
            (parent_rgb[0], parent_rgb[1], parent_rgb[2]),
        );
        [r, g, b]
    }

    #[inline]
    fn resolve_lw(&self, e: &EntityType, eff_layer: &str) -> f32 {
        let c = e.common();
        let ctb_mul = self.lut.lw_mul(c.color, eff_layer, self.layer_states);
        if (ctb_mul - 1.0).abs() > 0.02 {
            return (self.base_lw * ctb_mul).clamp(0.16, 3.0);
        }
        // Native DWG entity/layer lineweight hierarchy (thin 0.05..0.15mm lighter than structural >=0.30mm)
        let mm = match c.line_weight {
            LineWeight::ByLayer => self
                .layer_states
                .get(&eff_layer.to_ascii_lowercase())
                .and_then(|ls| ls.lineweight_mm),
            LineWeight::Value(_) => c.line_weight.millimeters(),
            _ => None,
        };
        if let Some(m) = mm.filter(|&v| v > 0.0) {
            let nat_mul = (m / 0.25).clamp(0.50, 2.8) as f32;
            (self.base_lw * nat_mul).clamp(0.16, 2.4)
        } else {
            self.base_lw
        }
    }

    fn resolve_linetype_name(&self, e: &EntityType, eff_layer: &str, parent_lt: &str) -> String {
        let c = e.common();
        let raw = c.linetype.trim();
        let mut lower = raw.to_ascii_lowercase();
        if lower.is_empty() {
            if let Some(lh) = c.linetype_handle {
                if let Some(n) = self.lt_by_handle.get(&lh) {
                    lower = n.clone();
                }
            }
        }
        if lower.is_empty() || lower == "bylayer" {
            self.layer_states
                .get(&eff_layer.to_ascii_lowercase())
                .map(|ls| ls.linetype.to_ascii_lowercase())
                .unwrap_or_else(|| "continuous".to_string())
        } else if lower == "byblock" {
            parent_lt.to_string()
        } else {
            lower
        }
    }

    fn resolve_dash_pt(&self, e: &EntityType, eff_layer: &str, parent_lt: &str, mat_scale: f64) -> Option<StrokeDash> {
        let lt_name = self.resolve_linetype_name(e, eff_layer, parent_lt);
        if lt_name.is_empty() || lt_name == "continuous" || lt_name == "solid" {
            return None;
        }
        let e_scale = e.common().linetype_scale;
        let eff_ltscale = self.ltscale_global
            * if e_scale.is_finite() && e_scale > 1e-6 {
                e_scale
            } else {
                1.0
            };
        let scale_pt = self.vp.scale * mat_scale.max(1e-6) * eff_ltscale;
        let arr = self
            .lt_dashes
            .get(&lt_name)
            .and_then(|elems| elems_to_dash_vec(elems, scale_pt))
            .or_else(|| {
                name_fallback_dash_px(&lt_name)
                    .map(|v| v.into_iter().map(|x| x * 0.68).collect())
            })?;
        if arr.len() < 2 || arr.iter().any(|&v| !v.is_finite() || v <= 0.0) {
            return None;
        }
        Some(StrokeDash {
            array: arr,
            offset: 0.0,
        })
    }

    fn stroke_path(
        &mut self,
        path: &krilla::geom::Path,
        rgb_col: [u8; 3],
        width: f32,
        dash: Option<StrokeDash>,
    ) {
        let cap = if dash.is_some() {
            LineCap::Butt
        } else {
            LineCap::Round
        };
        self.surface.set_fill(None);
        self.surface.set_stroke(Some(Stroke {
            paint: rgb::Color::new(rgb_col[0], rgb_col[1], rgb_col[2]).into(),
            width: width.max(0.15),
            miter_limit: 4.0,
            line_cap: cap,
            line_join: LineJoin::Round,
            opacity: NormalizedF32::ONE,
            dash,
        }));
        self.surface.draw_path(path);
        self.drawn += 1;
    }

    fn fill_path(&mut self, path: &krilla::geom::Path, rgb_col: [u8; 3], alpha: f32, rule: FillRule) {
        self.surface.set_stroke(None);
        self.surface.set_fill(Some(Fill {
            paint: rgb::Color::new(rgb_col[0], rgb_col[1], rgb_col[2]).into(),
            opacity: NormalizedF32::new(alpha.clamp(0.02, 1.0)).unwrap_or(NormalizedF32::ONE),
            rule,
        }));
        self.surface.draw_path(path);
        self.drawn += 1;
    }

    fn estimate_line_width_pt(s: &str, font_pt: f32) -> f32 {
        let mut w = 0.0_f32;
        for ch in s.chars() {
            if ch.is_ascii() {
                w += font_pt * 0.56;
            } else {
                w += font_pt * 1.02;
            }
        }
        w
    }

    fn wrap_text_lines(text: &str, font_pt: f32, max_w_pt: Option<f32>) -> Vec<String> {
        let mut out = Vec::new();
        for raw_line in text.split('\n') {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(limit) = max_w_pt else {
                out.push(trimmed.to_string());
                continue;
            };
            if limit < font_pt * 0.9 || Self::estimate_line_width_pt(trimmed, font_pt) <= limit * 1.08 {
                out.push(trimmed.to_string());
                continue;
            }
            let mut cur = String::new();
            let mut cur_w = 0.0_f32;
            for ch in trimmed.chars() {
                let cw = if ch.is_ascii() { font_pt * 0.56 } else { font_pt * 1.02 };
                if !cur.is_empty() && cur_w + cw > limit * 1.05 {
                    out.push(cur);
                    cur = String::new();
                    cur_w = 0.0;
                    if ch == ' ' {
                        continue;
                    }
                }
                cur.push(ch);
                cur_w += cw;
            }
            if !cur.is_empty() {
                out.push(cur);
            }
        }
        out.truncate(12);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_styled(
        &mut self,
        text: &str,
        wx: f64,
        wy: f64,
        height_cad: f64,
        rot_rad: f64,
        width_factor: f64,
        h_align: f32, // 0.0 = left, 0.5 = center, 1.0 = right
        v_align: f32, // 0.0 = bottom/baseline, 0.5 = middle, 1.0 = top
        rect_w_cad: Option<f64>,
        rgb_col: [u8; 3],
    ) {
        self.draw_text_styled_u(
            text, wx, wy, height_cad, rot_rad, width_factor, h_align, v_align, rect_w_cad, false,
            rgb_col,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_styled_u(
        &mut self,
        text: &str,
        wx: f64,
        wy: f64,
        height_cad: f64,
        rot_rad: f64,
        width_factor: f64,
        h_align: f32,
        v_align: f32,
        rect_w_cad: Option<f64>,
        underlined: bool,
        rgb_col: [u8; 3],
    ) {
        let Some(ref font) = self.font else {
            return;
        };
        let cleaned = text.trim();
        if cleaned.is_empty() {
            return;
        }
        let wf = (if width_factor.is_finite() && width_factor > 0.15 {
            width_factor
        } else {
            1.0
        } as f32)
            .clamp(0.45, 1.4);
        // CAD text height is cap height (~0.75 of TTF em-square) -> scale by 1.26x to match AutoCAD/ezdxf
        let mut font_pt = (height_cad.abs() * self.vp.scale * 1.26) as f32;
        if font_pt < 1.2 || !font_pt.is_finite() {
            return;
        }
        font_pt = font_pt.min(84.0);
        let max_w_pt = rect_w_cad
            .filter(|&w| w.is_finite() && w > 1e-4)
            .map(|w| (w * self.vp.scale) as f32 / wf.max(0.45));
        // If wrapped inside a very narrow table cell, gently tighten font size so CJK fits cleanly
        if let Some(mw) = max_w_pt {
            if mw > 2.0 && font_pt > mw * 0.72 {
                font_pt = (mw * 0.62).max(2.6).min(font_pt);
            }
        }
        let lines = Self::wrap_text_lines(cleaned, font_pt, max_w_pt);
        if lines.is_empty() {
            return;
        }
        let (x, y) = self.vp.world_to_pt(wx, wy);
        if x < -50.0
            || y < -50.0
            || x > self.vp.width_pt + 50.0
            || y > self.vp.height_pt + 50.0
        {
            return;
        }
        let mut total_rot = rot_rad;
        if self.vp.do_rot {
            total_rot = rot_rad + self.vp.sin_a.atan2(self.vp.cos_a);
        }
        let deg_y_down = -(total_rot.to_degrees() as f32);
        let needs_rot = deg_y_down.abs() > 0.5;
        let needs_scale = (wf - 1.0).abs() > 0.04;
        if needs_rot {
            self.surface
                .push_transform(&Transform::from_rotate_at(deg_y_down, x, y));
        }
        if needs_scale {
            // Scale horizontally around anchor x: x' = wf * x + x * (1 - wf)
            self.surface.push_transform(&Transform::from_row(
                wf,
                0.0,
                0.0,
                1.0,
                x * (1.0 - wf),
                0.0,
            ));
        }
        self.surface.set_stroke(None);
        self.surface.set_fill(Some(Fill {
            paint: rgb::Color::new(rgb_col[0], rgb_col[1], rgb_col[2]).into(),
            opacity: NormalizedF32::ONE,
            rule: FillRule::NonZero,
        }));
        let line_h = font_pt * 1.18;
        let total_h = (lines.len() as f32) * line_h;
        // Baseline of line 0 relative to anchor y:
        // v_align=0.0 (baseline): y0 = y - (lines.len()-1)*line_h
        // v_align=0.5 (middle):   y0 = y - 0.5*total_h + font_pt*0.82
        // v_align=1.0 (top):      y0 = y + font_pt*0.86
        let y0 = if v_align > 0.75 {
            y + font_pt * 0.86
        } else if v_align > 0.25 {
            y - 0.5 * total_h + font_pt * 0.82
        } else {
            y - ((lines.len().saturating_sub(1)) as f32) * line_h
        };
        for (idx, line) in lines.iter().enumerate() {
            let lw_est = Self::estimate_line_width_pt(line, font_pt);
            let lx = x - lw_est * h_align;
            let ly = y0 + (idx as f32) * line_h;
            self.surface.draw_text(
                Point::from_xy(lx, ly),
                font.clone(),
                font_pt,
                line,
                false,
                TextDirection::Auto,
            );
            if underlined && lw_est > 1.0 {
                let uy = ly + (font_pt * 0.14).max(0.8);
                let mut upb = PathBuilder::new();
                upb.move_to(lx, uy);
                upb.line_to(lx + lw_est, uy);
                if let Some(up) = upb.finish() {
                    self.surface.set_fill(None);
                    self.surface.set_stroke(Some(Stroke {
                        paint: rgb::Color::new(rgb_col[0], rgb_col[1], rgb_col[2]).into(),
                        width: (font_pt * 0.065).clamp(0.35, 1.8),
                        miter_limit: 4.0,
                        line_cap: LineCap::Butt,
                        line_join: LineJoin::Miter,
                        opacity: NormalizedF32::ONE,
                        dash: None,
                    }));
                    self.surface.draw_path(&up);
                    // Restore text fill state for subsequent lines
                    self.surface.set_stroke(None);
                    self.surface.set_fill(Some(Fill {
                        paint: rgb::Color::new(rgb_col[0], rgb_col[1], rgb_col[2]).into(),
                        opacity: NormalizedF32::ONE,
                        rule: FillRule::NonZero,
                    }));
                }
            }
            self.text_drawn += 1;
        }
        if needs_scale {
            self.surface.pop();
        }
        if needs_rot {
            self.surface.pop();
        }
    }

    fn draw_text_str(
        &mut self,
        text: &str,
        wx: f64,
        wy: f64,
        height_cad: f64,
        rot_rad: f64,
        rgb_col: [u8; 3],
    ) {
        self.draw_text_styled(text, wx, wy, height_cad, rot_rad, 0.82, 0.0, 0.0, None, rgb_col);
    }

    fn draw_entity(
        &mut self,
        e: &EntityType,
        mat: Mat2D,
        parent_rgb: [u8; 3],
        parent_lt: &str,
        parent_layer: &str,
        depth: usize,
        stack: &mut HashSet<String>,
    ) {
        if depth > 8 || !entity_is_visible(e, self.layer_states) {
            return;
        }
        let eff_layer = self.effective_layer(&e.common().layer, parent_layer);
        if !self
            .layer_states
            .get(&eff_layer.to_ascii_lowercase())
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return;
        }
        if !self.vp_frozen_layers.is_empty()
            && self
                .vp_frozen_layers
                .contains(&eff_layer.to_ascii_lowercase())
        {
            return;
        }
        let col = self.resolve_color(e, eff_layer, parent_rgb);
        let mat_scale = mat.scale_est();
        let lw = self.resolve_lw(e, eff_layer);
        let dash = self.resolve_dash_pt(e, eff_layer, parent_lt, mat_scale);
        let cur_lt = self.resolve_linetype_name(e, eff_layer, parent_lt);

        match e {
            EntityType::Line(ln) => {
                let (x0, y0) = mat.apply(ln.start.x, ln.start.y);
                let (x1, y1) = mat.apply(ln.end.x, ln.end.y);
                let (px0, py0) = self.vp.world_to_pt(x0, y0);
                let (px1, py1) = self.vp.world_to_pt(x1, y1);
                if self.subpixel_cull && (px1 - px0).hypot(py1 - py0) < 0.25 {
                    return;
                }
                let mut pb = PathBuilder::new();
                pb.move_to(px0, py0);
                pb.line_to(px1, py1);
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, dash);
                }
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
                            let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                            let (wx, wy) = mat.apply(ox, oy);
                            (wx, wy, v.start_width * mat_scale, v.end_width * mat_scale)
                        })
                        .collect();
                    let quads = build_var_width_quads(&wverts, lp.is_closed);
                    if !quads.is_empty() {
                        let mut qpb = PathBuilder::new();
                        for q in &quads {
                            if q.len() >= 3 {
                                let (sx0, sy0) = self.vp.world_to_pt(q[0].0, q[0].1);
                                qpb.move_to(sx0, sy0);
                                for &(wx, wy) in &q[1..] {
                                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                                    qpb.line_to(sx, sy);
                                }
                                qpb.close();
                            }
                        }
                        if let Some(qp) = qpb.finish() {
                            self.fill_path(&qp, col, 1.0, FillRule::NonZero);
                        }
                    }
                }
                let mut pb = PathBuilder::new();
                let mut prev = ocs_xy(lp.normal.z, lp.vertices[0].location.x, lp.vertices[0].location.y);
                let (wx0, wy0) = mat.apply(prev.0, prev.1);
                let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                pb.move_to(sx0, sy0);
                let b_sign = if lp.normal.z < -0.999 { -1.0 } else { 1.0 };
                for i in 1..lp.vertices.len() {
                    let cur = ocs_xy(lp.normal.z, lp.vertices[i].location.x, lp.vertices[i].location.y);
                    append_bulge_arc_pdf(
                        &mut pb,
                        &self.vp,
                        mat,
                        prev,
                        cur,
                        lp.vertices[i - 1].bulge * b_sign,
                    );
                    prev = cur;
                }
                if lp.is_closed && lp.vertices.len() >= 3 {
                    let first = ocs_xy(lp.normal.z, lp.vertices[0].location.x, lp.vertices[0].location.y);
                    let last_b = lp.vertices[lp.vertices.len() - 1].bulge * b_sign;
                    if last_b.abs() > 1e-6 {
                        append_bulge_arc_pdf(&mut pb, &self.vp, mat, prev, first, last_b);
                    }
                    pb.close();
                }
                if let Some(p) = pb.finish() {
                    let eff_lw = if lp.constant_width > 0.0 {
                        ((lp.constant_width * mat_scale * self.vp.scale) as f32).clamp(lw, 4.5)
                    } else {
                        lw
                    };
                    self.stroke_path(&p, col, eff_lw, dash);
                }
            }
            EntityType::Polyline2D(p2) => {
                if p2.vertices.len() < 2 {
                    return;
                }
                let mut pb = PathBuilder::new();
                let b_sign = if p2.normal.z < -0.999 { -1.0 } else { 1.0 };
                let mut prev = ocs_xy(p2.normal.z, p2.vertices[0].location.x, p2.vertices[0].location.y);
                let (wx0, wy0) = mat.apply(prev.0, prev.1);
                let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                pb.move_to(sx0, sy0);
                for i in 1..p2.vertices.len() {
                    let cur = ocs_xy(p2.normal.z, p2.vertices[i].location.x, p2.vertices[i].location.y);
                    append_bulge_arc_pdf(
                        &mut pb,
                        &self.vp,
                        mat,
                        prev,
                        cur,
                        p2.vertices[i - 1].bulge * b_sign,
                    );
                    prev = cur;
                }
                if p2.flags.is_closed() {
                    if p2.vertices.len() >= 3 {
                        let first = ocs_xy(p2.normal.z, p2.vertices[0].location.x, p2.vertices[0].location.y);
                        let last_b = p2.vertices[p2.vertices.len() - 1].bulge * b_sign;
                        if last_b.abs() > 1e-6 {
                            append_bulge_arc_pdf(&mut pb, &self.vp, mat, prev, first, last_b);
                        }
                    }
                    pb.close();
                }
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, dash);
                }
            }
            EntityType::Polyline3D(p3) => {
                if p3.vertices.len() < 2 {
                    return;
                }
                let mut pb = PathBuilder::new();
                let (wx0, wy0) = mat.apply(p3.vertices[0].position.x, p3.vertices[0].position.y);
                let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                pb.move_to(sx0, sy0);
                for v in &p3.vertices[1..] {
                    let (wx, wy) = mat.apply(v.position.x, v.position.y);
                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                    pb.line_to(sx, sy);
                }
                if p3.flags.closed {
                    pb.close();
                }
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, dash);
                }
            }
            EntityType::Polyline(pl) => {
                if pl.vertices.len() < 2 {
                    return;
                }
                let mut pb = PathBuilder::new();
                let (wx0, wy0) = mat.apply(pl.vertices[0].location.x, pl.vertices[0].location.y);
                let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                pb.move_to(sx0, sy0);
                for v in &pl.vertices[1..] {
                    let (wx, wy) = mat.apply(v.location.x, v.location.y);
                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                    pb.line_to(sx, sy);
                }
                if pl.flags.is_closed() {
                    pb.close();
                }
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, dash);
                }
            }
            EntityType::Circle(c) => {
                let (cx, cy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                let r = c.radius.abs();
                if r < 1e-9 || (self.subpixel_cull && r * mat_scale * self.vp.scale < 0.25) {
                    return;
                }
                let steps = ((r * mat_scale * self.vp.scale * 0.9).ceil() as usize).clamp(16, 72);
                let mut pb = PathBuilder::new();
                for i in 0..steps {
                    let a = TAU * (i as f64 / steps as f64);
                    let (wx, wy) = mat.apply(cx + r * a.cos(), cy + r * a.sin());
                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                    if i == 0 {
                        pb.move_to(sx, sy);
                    } else {
                        pb.line_to(sx, sy);
                    }
                }
                pb.close();
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, dash);
                }
            }
            EntityType::Arc(a) => {
                let r = a.radius.abs();
                if r < 1e-9 || (self.subpixel_cull && r * mat_scale * self.vp.scale < 0.25) {
                    return;
                }
                let (cx, cy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
                let raw_diff = a.end_angle - a.start_angle;
                let mut sweep = raw_diff.rem_euclid(TAU);
                if sweep < 1e-6 {
                    if raw_diff.abs() < 1e-4 {
                        return;
                    }
                    sweep = TAU;
                }
                let steps = ((sweep * 14.0).ceil() as usize).clamp(8, 64);
                let mut pb = PathBuilder::new();
                for i in 0..=steps {
                    let ang = a.start_angle + sweep * (i as f64 / steps as f64);
                    let lx = cx + r * ang.cos();
                    let ly = cy + r * ang.sin();
                    let (ox, oy) = if a.normal.z < -0.999 {
                        (cx - r * ang.cos(), ly)
                    } else {
                        (lx, ly)
                    };
                    let (wx, wy) = mat.apply(ox, oy);
                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                    if i == 0 {
                        pb.move_to(sx, sy);
                    } else {
                        pb.line_to(sx, sy);
                    }
                }
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, dash);
                }
            }
            EntityType::Ellipse(el) => {
                let maj_x = el.major_axis.x;
                let maj_y = el.major_axis.y;
                let ratio = el.minor_axis_ratio.abs();
                let min_x = -maj_y * ratio;
                let min_y = maj_x * ratio;
                let mut sweep = (el.end_parameter - el.start_parameter).rem_euclid(TAU);
                if sweep < 1e-6 {
                    sweep = TAU;
                }
                let steps = ((sweep * 14.0).ceil() as usize).clamp(12, 64);
                let mut pb = PathBuilder::new();
                for i in 0..=steps {
                    let t = el.start_parameter + sweep * (i as f64 / steps as f64);
                    let lx = el.center.x + maj_x * t.cos() + min_x * t.sin();
                    let ly = el.center.y + maj_y * t.cos() + min_y * t.sin();
                    let (wx, wy) = mat.apply(lx, ly);
                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                    if i == 0 {
                        pb.move_to(sx, sy);
                    } else {
                        pb.line_to(sx, sy);
                    }
                }
                if (sweep - TAU).abs() < 1e-3 {
                    pb.close();
                }
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, dash);
                }
            }
            EntityType::Spline(sp) => {
                let eval_pts = crate::eval_spline_2d(sp);
                if eval_pts.len() < 2 {
                    return;
                }
                let mut pb = PathBuilder::new();
                for (i, (x, y)) in eval_pts.into_iter().enumerate() {
                    let (wx, wy) = mat.apply(x, y);
                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                    if i == 0 {
                        pb.move_to(sx, sy);
                    } else {
                        pb.line_to(sx, sy);
                    }
                }
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, dash);
                }
            }
            EntityType::MLine(ml) => {
                if ml.vertices.len() >= 2 {
                    let mut pb = PathBuilder::new();
                    for (i, v) in ml.vertices.iter().enumerate() {
                        let (wx, wy) = mat.apply(v.position.x, v.position.y);
                        let (sx, sy) = self.vp.world_to_pt(wx, wy);
                        if i == 0 {
                            pb.move_to(sx, sy);
                        } else {
                            pb.line_to(sx, sy);
                        }
                    }
                    if (ml.flags.bits() & 2) != 0 {
                        pb.close();
                    }
                    if let Some(p) = pb.finish() {
                        self.stroke_path(&p, col, lw, dash);
                    }
                }
            }
            EntityType::Solid(s) => {
                let c = e.common();
                let fcol = self.resolve_fill_color(c.color, eff_layer, parent_rgb);
                let alpha = transparency_to_alpha_f32(c.transparency);
                let mut pb = PathBuilder::new();
                let pts = [s.first_corner, s.second_corner, s.fourth_corner, s.third_corner];
                for (i, pt) in pts.iter().enumerate() {
                    let (ox, oy) = ocs_xy(s.normal.z, pt.x, pt.y);
                    let (wx, wy) = mat.apply(ox, oy);
                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                    if i == 0 {
                        pb.move_to(sx, sy);
                    } else {
                        pb.line_to(sx, sy);
                    }
                }
                pb.close();
                if let Some(p) = pb.finish() {
                    self.fill_path(&p, fcol, alpha, FillRule::EvenOdd);
                }
            }
            EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_)
            | EntityType::Face3D(_) => {
                let edges = crate::fidelity_ext::collect_mesh_wireframe_edges(e);
                for chunk in edges.chunks(4096) {
                    let mut pb = PathBuilder::new();
                    let mut any = false;
                    for &(p0, p1) in chunk {
                        let (wx0, wy0) = mat.apply(p0.0, p0.1);
                        let (wx1, wy1) = mat.apply(p1.0, p1.1);
                        let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                        let (sx1, sy1) = self.vp.world_to_pt(wx1, wy1);
                        if sx0.is_finite() && sy0.is_finite() && sx1.is_finite() && sy1.is_finite() {
                            pb.move_to(sx0, sy0);
                            pb.line_to(sx1, sy1);
                            any = true;
                        }
                    }
                    if any {
                        if let Some(p) = pb.finish() {
                            let d = dash.as_ref().map(|sd| StrokeDash {
                                array: sd.array.clone(),
                                offset: sd.offset,
                            });
                            self.stroke_path(&p, col, lw, d);
                        }
                    }
                }
            }
            EntityType::Hatch(h) => {
                if self.skip_hatch || h.paths.is_empty() {
                    return;
                }
                let mut pb = PathBuilder::new();
                let mut has_any = false;
                let mut ocs_xmin = f64::INFINITY;
                let mut ocs_ymin = f64::INFINITY;
                let mut ocs_xmax = f64::NEG_INFINITY;
                let mut ocs_ymax = f64::NEG_INFINITY;
                let mut track_ocs = |lx: f64, ly: f64| {
                    ocs_xmin = ocs_xmin.min(lx);
                    ocs_ymin = ocs_ymin.min(ly);
                    ocs_xmax = ocs_xmax.max(lx);
                    ocs_ymax = ocs_ymax.max(ly);
                };
                for bp in &h.paths {
                    if bp.edges.is_empty() {
                        continue;
                    }
                    let mut started = false;
                    for edge in &bp.edges {
                        match edge {
                            BoundaryEdge::Polyline(pe) => {
                                if pe.vertices.len() >= 2 {
                                    let mut prev = (pe.vertices[0].x, pe.vertices[0].y);
                                    track_ocs(prev.0, prev.1);
                                    let (ox0, oy0) = ocs_xy(h.normal.z, prev.0, prev.1);
                                    let (wx0, wy0) = mat.apply(ox0, oy0);
                                    let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                                    pb.move_to(sx0, sy0);
                                    for i in 1..pe.vertices.len() {
                                        let cur = (pe.vertices[i].x, pe.vertices[i].y);
                                        track_ocs(cur.0, cur.1);
                                        let p0 = ocs_xy(h.normal.z, prev.0, prev.1);
                                        let p1 = ocs_xy(h.normal.z, cur.0, cur.1);
                                        let bulge = if h.normal.z < -0.999 {
                                            -pe.vertices[i - 1].z
                                        } else {
                                            pe.vertices[i - 1].z
                                        };
                                        append_bulge_arc_pdf(&mut pb, &self.vp, mat, p0, p1, bulge);
                                        prev = cur;
                                    }
                                    if pe.is_closed {
                                        let first = (pe.vertices[0].x, pe.vertices[0].y);
                                        let last_b = pe.vertices[pe.vertices.len() - 1].z;
                                        if last_b.abs() > 1e-6 {
                                            let p0 = ocs_xy(h.normal.z, prev.0, prev.1);
                                            let p1 = ocs_xy(h.normal.z, first.0, first.1);
                                            let bulge = if h.normal.z < -0.999 { -last_b } else { last_b };
                                            append_bulge_arc_pdf(&mut pb, &self.vp, mat, p0, p1, bulge);
                                        }
                                        pb.close();
                                    }
                                    has_any = true;
                                }
                            }
                            BoundaryEdge::Line(le) => {
                                track_ocs(le.start.x, le.start.y);
                                track_ocs(le.end.x, le.end.y);
                                let (ox0, oy0) = ocs_xy(h.normal.z, le.start.x, le.start.y);
                                let (ox1, oy1) = ocs_xy(h.normal.z, le.end.x, le.end.y);
                                let (x0, y0) = mat.apply(ox0, oy0);
                                let (x1, y1) = mat.apply(ox1, oy1);
                                let (sx0, sy0) = self.vp.world_to_pt(x0, y0);
                                let (sx1, sy1) = self.vp.world_to_pt(x1, y1);
                                if !started {
                                    pb.move_to(sx0, sy0);
                                    started = true;
                                }
                                pb.line_to(sx1, sy1);
                                has_any = true;
                            }
                            BoundaryEdge::CircularArc(ae) => {
                                let r = ae.radius.abs();
                                let mut sweep = (ae.end_angle - ae.start_angle).rem_euclid(TAU);
                                if sweep < 1e-6 {
                                    sweep = TAU;
                                }
                                let steps = ((sweep * 10.0).ceil() as usize).clamp(6, 36);
                                for i in 0..=steps {
                                    let ang = if ae.counter_clockwise {
                                        ae.start_angle + sweep * (i as f64 / steps as f64)
                                    } else {
                                        -ae.start_angle - sweep * (i as f64 / steps as f64)
                                    };
                                    let lx = ae.center.x + r * ang.cos();
                                    let ly = ae.center.y + r * ang.sin();
                                    track_ocs(lx, ly);
                                    let (ox, oy) = ocs_xy(h.normal.z, lx, ly);
                                    let (wx, wy) = mat.apply(ox, oy);
                                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                                    if i == 0 && !started {
                                        pb.move_to(sx, sy);
                                        started = true;
                                    } else {
                                        pb.line_to(sx, sy);
                                    }
                                }
                                has_any = true;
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
                                    let steps = ((sweep * 10.0).ceil() as usize).clamp(8, 36);
                                    for i in 0..=steps {
                                        let t = if ea.counter_clockwise {
                                            ea.start_angle + sweep * (i as f64 / steps as f64)
                                        } else {
                                            -ea.start_angle - sweep * (i as f64 / steps as f64)
                                        };
                                        let ex = a_len * t.cos();
                                        let ey = b_len * t.sin();
                                        let lx = ea.center.x + ex * cr - ey * sr;
                                        let ly = ea.center.y + ex * sr + ey * cr;
                                        track_ocs(lx, ly);
                                        let (ox, oy) = ocs_xy(h.normal.z, lx, ly);
                                        let (wx, wy) = mat.apply(ox, oy);
                                        let (sx, sy) = self.vp.world_to_pt(wx, wy);
                                        if i == 0 && !started {
                                            pb.move_to(sx, sy);
                                            started = true;
                                        } else {
                                            pb.line_to(sx, sy);
                                        }
                                    }
                                    has_any = true;
                                }
                            }
                            BoundaryEdge::Spline(se) => {
                                for (i, cp) in se.control_points.iter().enumerate() {
                                    track_ocs(cp.x, cp.y);
                                    let (ox, oy) = ocs_xy(h.normal.z, cp.x, cp.y);
                                    let (wx, wy) = mat.apply(ox, oy);
                                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                                    if i == 0 && !started {
                                        pb.move_to(sx, sy);
                                        started = true;
                                    } else {
                                        pb.line_to(sx, sy);
                                    }
                                    has_any = true;
                                }
                            }
                        }
                    }
                    if started {
                        pb.close();
                    }
                }
                if has_any {
                    if let Some(p) = pb.finish() {
                        let c = e.common();
                        let alpha = transparency_to_alpha_f32(c.transparency);
                        let fill_rule = match h.style {
                            HatchStyleType::Ignore => FillRule::NonZero,
                            _ => FillRule::EvenOdd,
                        };
                        if h.is_solid || h.gradient_color.enabled {
                            let fcol = if h.gradient_color.enabled && !h.gradient_color.colors.is_empty() {
                                self.resolve_fill_color(
                                    h.gradient_color.colors[0].color,
                                    eff_layer,
                                    parent_rgb,
                                )
                            } else {
                                self.resolve_fill_color(c.color, eff_layer, parent_rgb)
                            };
                            self.fill_path(&p, fcol, alpha, fill_rule);
                        } else if let Some(pat_segs) = generate_hatch_pattern_segments(
                            h,
                            (ocs_xmin, ocs_ymin, ocs_xmax, ocs_ymax),
                            self.vp.scale * mat_scale,
                            3500,
                        ) {
                            // True vector PDF hatch pattern clipped cleanly via PDF clip path!
                            let mut lpb = PathBuilder::new();
                            let mut any_l = false;
                            for ((x0, y0), (x1, y1)) in pat_segs {
                                let (ox0, oy0) = ocs_xy(h.normal.z, x0, y0);
                                let (ox1, oy1) = ocs_xy(h.normal.z, x1, y1);
                                let (wx0, wy0) = mat.apply(ox0, oy0);
                                let (wx1, wy1) = mat.apply(ox1, oy1);
                                let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                                let (sx1, sy1) = self.vp.world_to_pt(wx1, wy1);
                                if sx0.is_finite() && sy0.is_finite() && sx1.is_finite() && sy1.is_finite() {
                                    lpb.move_to(sx0, sy0);
                                    lpb.line_to(sx1, sy1);
                                    any_l = true;
                                }
                            }
                            if any_l {
                                if let Some(lp_path) = lpb.finish() {
                                    self.surface.push_clip_path(&p, &fill_rule);
                                    self.surface.set_fill(None);
                                    self.surface.set_stroke(Some(Stroke {
                                        paint: rgb::Color::new(col[0], col[1], col[2]).into(),
                                        width: (lw * 0.58).max(0.16),
                                        miter_limit: 4.0,
                                        line_cap: LineCap::Butt,
                                        line_join: LineJoin::Miter,
                                        opacity: NormalizedF32::new(alpha.clamp(0.05, 1.0))
                                            .unwrap_or(NormalizedF32::ONE),
                                        dash: None,
                                    }));
                                    self.surface.draw_path(&lp_path);
                                    self.surface.pop();
                                    self.drawn += 1;
                                }
                            }
                        } else {
                            // Sub-pixel dense pattern fallback: subtle tint
                            self.fill_path(&p, col, (0.12 * alpha).max(0.04), FillRule::EvenOdd);
                        }
                    }
                }
            }
            EntityType::Leader(ld) => {
                if ld.vertices.len() >= 2 {
                    let mut pb = PathBuilder::new();
                    let wpts: Vec<(f64, f64)> =
                        ld.vertices.iter().map(|v| mat.apply(v.x, v.y)).collect();
                    for (i, &(wx, wy)) in wpts.iter().enumerate() {
                        let (sx, sy) = self.vp.world_to_pt(wx, wy);
                        if i == 0 {
                            pb.move_to(sx, sy);
                        } else {
                            pb.line_to(sx, sy);
                        }
                    }
                    if let Some(p) = pb.finish() {
                        self.stroke_path(&p, col, lw, dash);
                    }
                    // Solid arrowhead at leader tip
                    let tip = wpts[0];
                    let nxt = wpts[1];
                    let dx = nxt.0 - tip.0;
                    let dy = nxt.1 - tip.1;
                    let d = dx.hypot(dy);
                    if d > 1e-6 {
                        let alen = (4.5 / self.vp.scale.max(1e-9)).min(d * 0.35);
                        let (ux, uy) = (dx / d, dy / d);
                        let (px, py) = (-uy, ux);
                        let (bx, by) = (tip.0 + ux * alen, tip.1 + uy * alen);
                        let aw = alen * 0.32;
                        let (t0, t1) = self.vp.world_to_pt(tip.0, tip.1);
                        let (a0, a1) = self.vp.world_to_pt(bx + px * aw, by + py * aw);
                        let (b0, b1) = self.vp.world_to_pt(bx - px * aw, by - py * aw);
                        let mut apb = PathBuilder::new();
                        apb.move_to(t0, t1);
                        apb.line_to(a0, a1);
                        apb.line_to(b0, b1);
                        apb.close();
                        if let Some(ap) = apb.finish() {
                            self.fill_path(&ap, col, 1.0, FillRule::NonZero);
                        }
                    }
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
                                let mut pb = PathBuilder::new();
                                for (i, &(wx, wy)) in wpts.iter().enumerate() {
                                    let (sx, sy) = self.vp.world_to_pt(wx, wy);
                                    if i == 0 {
                                        pb.move_to(sx, sy);
                                    } else {
                                        pb.line_to(sx, sy);
                                    }
                                }
                                if let Some(p) = pb.finish() {
                                    self.stroke_path(&p, col, lw, None);
                                }
                                let tip = wpts[0];
                                let nxt = wpts[1];
                                let dx = nxt.0 - tip.0;
                                let dy = nxt.1 - tip.1;
                                let d = dx.hypot(dy);
                                if d > 1e-6 {
                                    let alen = (4.5 / self.vp.scale.max(1e-9)).min(d * 0.35);
                                    let (ux, uy) = (dx / d, dy / d);
                                    let (px, py) = (-uy, ux);
                                    let (bx, by) = (tip.0 + ux * alen, tip.1 + uy * alen);
                                    let aw = alen * 0.32;
                                    let (t0, t1) = self.vp.world_to_pt(tip.0, tip.1);
                                    let (a0, a1) = self.vp.world_to_pt(bx + px * aw, by + py * aw);
                                    let (b0, b1) = self.vp.world_to_pt(bx - px * aw, by - py * aw);
                                    let mut apb = PathBuilder::new();
                                    apb.move_to(t0, t1);
                                    apb.line_to(a0, a1);
                                    apb.line_to(b0, b1);
                                    apb.close();
                                    if let Some(ap) = apb.finish() {
                                        self.fill_path(&ap, col, 1.0, FillRule::NonZero);
                                    }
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
                        let (sx0, sy0) = self.vp.world_to_pt(conn.0, conn.1);
                        let (sx1, sy1) = self.vp.world_to_pt(end.0, end.1);
                        let mut dpb = PathBuilder::new();
                        dpb.move_to(sx0, sy0);
                        dpb.line_to(sx1, sy1);
                        if let Some(dp) = dpb.finish() {
                            self.stroke_path(&dp, col, lw, None);
                        }
                    }
                }
                let txt = strip_mtext_multiline(&ml.context.text_string, "");
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(ml.context.text_location.x, ml.context.text_location.y);
                    self.draw_text_str(
                        &txt,
                        wx,
                        wy,
                        ml.context.text_height * mat_scale,
                        ml.context.text_rotation,
                        col,
                    );
                }
            }
            EntityType::Text(t) => {
                let underlined = cad_text_has_underline(&t.value);
                let font_name = self.style_font_name(&t.style);
                let txt = decode_cad_text_with_font_rs(&t.value, font_name);
                if !txt.trim().is_empty() {
                    let h_align = match t.horizontal_alignment {
                        TextHorizontalAlignment::Center
                        | TextHorizontalAlignment::Middle
                        | TextHorizontalAlignment::Fit
                        | TextHorizontalAlignment::Aligned => 0.5,
                        TextHorizontalAlignment::Right => 1.0,
                        _ => 0.0,
                    };
                    let v_align = match t.vertical_alignment {
                        TextVerticalAlignment::Top => 1.0,
                        TextVerticalAlignment::Middle => 0.5,
                        _ => {
                            if t.horizontal_alignment == TextHorizontalAlignment::Middle {
                                0.5
                            } else {
                                0.0
                            }
                        }
                    };
                    let (ox, oy) = text_anchor_ocs(t);
                    let (wx, wy) = mat.apply(ox, oy);
                    let (wf, eff_h) = resolve_style_wf_h(
                        &self.text_styles,
                        &t.style,
                        Some(t.width_factor),
                        t.height,
                        0.88,
                    );
                    let eff_rot = effective_text_rot(t.rotation, t.normal.z, &mat);
                    self.draw_text_styled_u(
                        &txt,
                        wx,
                        wy,
                        eff_h * mat_scale,
                        eff_rot,
                        wf,
                        h_align,
                        v_align,
                        None,
                        underlined,
                        col,
                    );
                }
            }
            EntityType::MText(m) => {
                let underlined = cad_text_has_underline(&m.value);
                let font_name = self.style_font_name(&m.style);
                let raw_dec = decode_cad_text_with_font_rs(&m.value, font_name);
                let (base_wf, base_h) = resolve_style_wf_h(&self.text_styles, &m.style, None, m.height, 0.78);
                let (h_eff, wf) = parse_mtext_leading_hw(&raw_dec, base_h, base_wf);
                let mtext_col = if let Some(aci) = extract_mtext_inline_aci(&raw_dec) {
                    let oc = match aci {
                        0 => acadrust::types::Color::ByBlock,
                        256 => acadrust::types::Color::ByLayer,
                        idx => acadrust::types::Color::from_index(idx),
                    };
                    let (r, g, b) = self.lut.resolve(
                        oc,
                        eff_layer,
                        self.layer_states,
                        (parent_rgb[0], parent_rgb[1], parent_rgb[2]),
                    );
                    [r, g, b]
                } else {
                    col
                };
                let txt = strip_mtext_multiline(&m.value, font_name);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(m.insertion_point.x, m.insertion_point.y);
                    let (h_align, v_align) = match m.attachment_point {
                        AttachmentPoint::TopLeft => (0.0, 1.0),
                        AttachmentPoint::TopCenter => (0.5, 1.0),
                        AttachmentPoint::TopRight => (1.0, 1.0),
                        AttachmentPoint::MiddleLeft => (0.0, 0.5),
                        AttachmentPoint::MiddleCenter => (0.5, 0.5),
                        AttachmentPoint::MiddleRight => (1.0, 0.5),
                        AttachmentPoint::BottomLeft => (0.0, 0.0),
                        AttachmentPoint::BottomCenter => (0.5, 0.0),
                        AttachmentPoint::BottomRight => (1.0, 0.0),
                    };
                    let rect_w = if m.rectangle_width > 1e-4 {
                        Some(m.rectangle_width * mat_scale)
                    } else {
                        None
                    };
                    let eff_rot = effective_text_rot(m.rotation, m.normal.z, &mat);
                    self.draw_text_styled_u(
                        &txt,
                        wx,
                        wy,
                        h_eff * mat_scale,
                        eff_rot,
                        wf,
                        h_align,
                        v_align,
                        rect_w,
                        underlined,
                        mtext_col,
                    );
                }
            }
            EntityType::AttributeEntity(att) => {
                if att.flags.invisible {
                    return;
                }
                let underlined = cad_text_has_underline(&att.value);
                let font_name = self.style_font_name(&att.text_style);
                let txt = decode_cad_text_with_font_rs(&att.value, font_name);
                if !txt.trim().is_empty() {
                    let (wf, eff_h) = resolve_style_wf_h(
                        &self.text_styles,
                        &att.text_style,
                        Some(att.width_factor),
                        att.height,
                        0.88,
                    );
                    let v_align = match att.vertical_alignment {
                        AttVAlign::Top => 1.0,
                        AttVAlign::Middle => 0.5,
                        _ => 0.0,
                    };
                    let (h_align, v_eff, use_ap) = match att.horizontal_alignment {
                        AttHAlign::Center => (0.5, v_align, true),
                        AttHAlign::Middle => (0.5, 0.5, true),
                        AttHAlign::Right => (1.0, v_align, true),
                        _ => (0.0, v_align, matches!(att.vertical_alignment, AttVAlign::Top | AttVAlign::Middle)),
                    };
                    let ap_ok = use_ap && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
                    let pt = if ap_ok { att.alignment_point } else { att.insertion_point };
                    let (ox, oy) = ocs_xy(att.normal.z, pt.x, pt.y);
                    let (wx, wy) = mat.apply(ox, oy);
                    let eff_rot = effective_text_rot(att.rotation, att.normal.z, &mat);
                    self.draw_text_styled_u(
                        &txt,
                        wx,
                        wy,
                        eff_h * mat_scale,
                        eff_rot,
                        wf,
                        h_align,
                        v_eff,
                        None,
                        underlined,
                        col,
                    );
                }
            }
            EntityType::Dimension(d) => {
                let base = d.base();
                if !base.block_name.is_empty() && !stack.contains(&base.block_name) {
                    if let Some(br) = self.doc.block_records.get(&base.block_name) {
                        if !br.entity_handles.is_empty() {
                            stack.insert(base.block_name.clone());
                            let handles = br.entity_handles.clone();
                            for h in handles {
                                if let Some(be) = self.doc.get_entity(h) {
                                    self.draw_entity(be, mat, col, &cur_lt, eff_layer, depth + 1, stack);
                                }
                            }
                            stack.remove(&base.block_name);
                            return;
                        }
                    }
                }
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
                    let h = if self.doc.header.text_height > 0.0 {
                        self.doc.header.text_height
                    } else {
                        (self.vp.xmax - self.vp.xmin) * 0.008
                    };
                    let eff_rot = effective_text_rot(0.0, base.normal.z, &mat);
                    self.draw_text_str(&shown, wx, wy, h * mat_scale, eff_rot, col);
                }
            }
            EntityType::Table(tb) => {
                if !tb.block_name.is_empty() && !stack.contains(&tb.block_name) {
                    if let Some(br) = self.doc.block_records.get(&tb.block_name) {
                        if !br.entity_handles.is_empty() {
                            stack.insert(tb.block_name.clone());
                            let tmat = mat.mul(&Mat2D::from_insert(
                                tb.insertion_point.x,
                                tb.insertion_point.y,
                                1.0,
                                1.0,
                                0.0,
                            ));
                            let handles = br.entity_handles.clone();
                            for h in handles {
                                if let Some(be) = self.doc.get_entity(h) {
                                    self.draw_entity(be, tmat, col, &cur_lt, eff_layer, depth + 1, stack);
                                }
                            }
                            stack.remove(&tb.block_name);
                            return;
                        }
                    }
                }
                // Merged-cell-aware direct ACAD_TABLE grid + FIELD-resolved cells
                if let Some(layout) = MergedTableLayout::from_table(tb) {
                    let mut pb = PathBuilder::new();
                    for (x0, x1, y) in layout.horiz_segments() {
                        let (wx0, wy0) = mat.apply(x0, y);
                        let (wx1, wy1) = mat.apply(x1, y);
                        let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                        let (sx1, sy1) = self.vp.world_to_pt(wx1, wy1);
                        pb.move_to(sx0, sy0);
                        pb.line_to(sx1, sy1);
                    }
                    for (x, y0, y1) in layout.vert_segments() {
                        let (wx0, wy0) = mat.apply(x, y0);
                        let (wx1, wy1) = mat.apply(x, y1);
                        let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                        let (sx1, sy1) = self.vp.world_to_pt(wx1, wy1);
                        pb.move_to(sx0, sy0);
                        pb.line_to(sx1, sy1);
                    }
                    if let Some(p) = pb.finish() {
                        self.stroke_path(&p, col, lw, None);
                    }
                    let base_ch = layout.base_text_height(tb);
                    for (ri, row) in tb.rows.iter().enumerate() {
                        for (ci, cell) in row.cells.iter().enumerate() {
                            let Some((rx0, ry_top, rx1, ry_bot)) = layout.anchor_rect(ri, ci) else {
                                continue;
                            };
                            let txt = resolve_table_cell_text(self.doc, cell);
                            if !txt.is_empty() {
                                let cw = (rx1 - rx0).abs().max(1.0);
                                let rh = (ry_top - ry_bot).abs().max(1.0);
                                let wf = 0.80f64;
                                let (eff_ch, wrapped) = fit_table_cell_lines(&txt, cw, rh, base_ch, wf);
                                let joined = wrapped.join("\n");
                                let (wx, wy) = mat.apply(0.5 * (rx0 + rx1), 0.5 * (ry_top + ry_bot));
                                self.draw_text_styled(
                                    &joined,
                                    wx,
                                    wy,
                                    eff_ch * mat_scale,
                                    0.0,
                                    wf,
                                    0.5,
                                    0.5,
                                    None,
                                    col,
                                );
                            }
                        }
                    }
                }
            }
            EntityType::Insert(ins) => {
                if depth >= 8 || stack.contains(&ins.block_name) {
                    return;
                }
                let Some(br) = self.doc.block_records.get(&ins.block_name) else {
                    return;
                };
                if br.entity_handles.is_empty() {
                    return;
                }
                let clip_pushed = if let Some((cx0, cy0, cx1, cy1)) =
                    resolve_insert_xclip_wcs_indexed(self.doc, self.xclip_map, ins)
                {
                    let (wx0, wy0) = mat.apply(cx0, cy0);
                    let (wx1, wy1) = mat.apply(cx1, cy1);
                    let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                    let (sx1, sy1) = self.vp.world_to_pt(wx1, wy1);
                    let mut cpb = PathBuilder::new();
                    if let Some(r) = Rect::from_ltrb(
                        sx0.min(sx1),
                        sy0.min(sy1),
                        sx0.max(sx1),
                        sy0.max(sy1),
                    ) {
                        cpb.push_rect(r);
                        if let Some(cp) = cpb.finish() {
                            self.surface.push_clip_path(&cp, &FillRule::NonZero);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };

                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                let rows = (ins.row_count.max(1) as usize).min(crate::MAX_MINSERT_GRID);
                let cols = (ins.column_count.max(1) as usize).min(crate::MAX_MINSERT_GRID);
                let cr = ins.rotation.cos();
                let sr = ins.rotation.sin();
                let eff_sx = mir * ins.x_scale();
                let eff_rot = mir * ins.rotation;
                let bp = br.base_point;
                let bp_mat = if bp.x.abs() > 1e-9 || bp.y.abs() > 1e-9 {
                    Some(Mat2D::from_insert(-bp.x, -bp.y, 1.0, 1.0, 0.0))
                } else {
                    None
                };
                let handles = br.entity_handles.clone();
                stack.insert(ins.block_name.clone());
                for r in 0..rows {
                    for c in 0..cols {
                        let ox_loc = (c as f64) * ins.column_spacing;
                        let oy_loc = (r as f64) * ins.row_spacing;
                        let tx = mir * (ins.insert_point.x + ox_loc * cr - oy_loc * sr);
                        let ty = ins.insert_point.y + ox_loc * sr + oy_loc * cr;
                        let local = Mat2D::from_insert(tx, ty, eff_sx, ins.y_scale(), eff_rot);
                        let mut combined = mat.mul(&local);
                        if let Some(ref bpm) = bp_mat {
                            combined = combined.mul(bpm);
                        }
                        for &h in &handles {
                            if let Some(be) = self.doc.get_entity(h) {
                                self.draw_entity(be, combined, col, &cur_lt, eff_layer, depth + 1, stack);
                            }
                        }
                    }
                }
                stack.remove(&ins.block_name);

                if clip_pushed {
                    self.surface.pop();
                }

                // Draw block attributes
                for att in &ins.attributes {
                    if att.flags.invisible {
                        continue;
                    }
                    let underlined = cad_text_has_underline(&att.value);
                    let font_name = self.style_font_name(&att.text_style);
                    let txt = decode_cad_text_with_font_rs(&att.value, font_name);
                    if !txt.trim().is_empty() {
                        let (wf, eff_h) = resolve_style_wf_h(
                            &self.text_styles,
                            &att.text_style,
                            Some(att.width_factor),
                            att.height,
                            0.88,
                        );
                        let v_align = match att.vertical_alignment {
                            AttVAlign::Top => 1.0,
                            AttVAlign::Middle => 0.5,
                            _ => 0.0,
                        };
                        let (h_align, v_eff, use_ap) = match att.horizontal_alignment {
                            AttHAlign::Center => (0.5, v_align, true),
                            AttHAlign::Middle => (0.5, 0.5, true),
                            AttHAlign::Right => (1.0, v_align, true),
                            _ => (0.0, v_align, matches!(att.vertical_alignment, AttVAlign::Top | AttVAlign::Middle)),
                        };
                        let ap_ok = use_ap && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
                        let pt = if ap_ok { att.alignment_point } else { att.insertion_point };
                        let (ox, oy) = ocs_xy(att.normal.z, pt.x, pt.y);
                        let att_layer = self.effective_layer(&att.common.layer, eff_layer);
                        let (ar, ag, ab) = self.lut.resolve(
                            att.common.color,
                            att_layer,
                            self.layer_states,
                            (col[0], col[1], col[2]),
                        );
                        let (wx, wy) = mat.apply(ox, oy);
                        let eff_rot = effective_text_rot(att.rotation, att.normal.z, &mat);
                        self.draw_text_styled_u(
                            &txt,
                            wx,
                            wy,
                            eff_h * mat_scale,
                            eff_rot,
                            wf,
                            h_align,
                            v_eff,
                            None,
                            underlined,
                            [ar, ag, ab],
                        );
                    }
                }
            }
            EntityType::Wipeout(w) => {
                let verts = w.world_boundary_vertices();
                if verts.len() >= 3 {
                    let mut pb = PathBuilder::new();
                    for (i, v) in verts.iter().enumerate() {
                        let (wx, wy) = mat.apply(v.x, v.y);
                        let (sx, sy) = self.vp.world_to_pt(wx, wy);
                        if i == 0 {
                            pb.move_to(sx, sy);
                        } else {
                            pb.line_to(sx, sy);
                        }
                    }
                    pb.close();
                    if let Some(p) = pb.finish() {
                        let bg = if self.lut.theme == ThemeMode::Dark {
                            [0, 0, 0]
                        } else {
                            [255, 255, 255]
                        };
                        self.fill_path(&p, bg, 1.0, FillRule::EvenOdd);
                    }
                }
            }
            EntityType::Ray(r) => {
                let dlen = r.direction.x.hypot(r.direction.y);
                if dlen > 1e-9 {
                    let span = ((self.vp.xmax - self.vp.xmin).max(self.vp.ymax - self.vp.ymin)).max(1e-6) * 2.0;
                    let (wx0, wy0) = mat.apply(r.base_point.x, r.base_point.y);
                    let (wx1, wy1) = mat.apply(
                        r.base_point.x + (r.direction.x / dlen) * span,
                        r.base_point.y + (r.direction.y / dlen) * span,
                    );
                    let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                    let (sx1, sy1) = self.vp.world_to_pt(wx1, wy1);
                    let mut pb = PathBuilder::new();
                    pb.move_to(sx0, sy0);
                    pb.line_to(sx1, sy1);
                    if let Some(p) = pb.finish() {
                        self.stroke_path(&p, col, lw * 0.75, dash);
                    }
                }
            }
            EntityType::XLine(xl) => {
                let dlen = xl.direction.x.hypot(xl.direction.y);
                if dlen > 1e-9 {
                    let span = ((self.vp.xmax - self.vp.xmin).max(self.vp.ymax - self.vp.ymin)).max(1e-6) * 2.0;
                    let ux = xl.direction.x / dlen;
                    let uy = xl.direction.y / dlen;
                    let (wx0, wy0) = mat.apply(xl.base_point.x - ux * span, xl.base_point.y - uy * span);
                    let (wx1, wy1) = mat.apply(xl.base_point.x + ux * span, xl.base_point.y + uy * span);
                    let (sx0, sy0) = self.vp.world_to_pt(wx0, wy0);
                    let (sx1, sy1) = self.vp.world_to_pt(wx1, wy1);
                    let mut pb = PathBuilder::new();
                    pb.move_to(sx0, sy0);
                    pb.line_to(sx1, sy1);
                    if let Some(p) = pb.finish() {
                        self.stroke_path(&p, col, lw * 0.75, dash);
                    }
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
                    self.draw_text_styled(&txt, wx, wy, 3.0 * mat_scale, rot, 0.85, 0.0, 0.5, None, col);
                }
            }
            EntityType::Point(pt) => {
                let (wx, wy) = mat.apply(pt.location.x, pt.location.y);
                let (sx, sy) = self.vp.world_to_pt(wx, wy);
                let mut pb = PathBuilder::new();
                pb.move_to(sx - 1.5, sy);
                pb.line_to(sx + 1.5, sy);
                pb.move_to(sx, sy - 1.5);
                pb.line_to(sx, sy + 1.5);
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, col, lw, None);
                }
            }
            EntityType::Extended(_) | EntityType::Unknown(_) => {
                if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback(e) {
                    if !pf.polylines.is_empty() || !pf.texts.is_empty() {
                        for poly in &pf.polylines {
                            if poly.len() < 2 {
                                continue;
                            }
                            let mut pb = PathBuilder::new();
                            let mut moved = false;
                            for &(px, py) in poly {
                                let (wx, wy) = mat.apply(px, py);
                                let (sx, sy) = self.vp.world_to_pt(wx, wy);
                                if sx.is_finite() && sy.is_finite() {
                                    if !moved {
                                        pb.move_to(sx, sy);
                                        moved = true;
                                    } else {
                                        pb.line_to(sx, sy);
                                    }
                                }
                            }
                            if moved {
                                if let Some(p) = pb.finish() {
                                    let d = dash.as_ref().map(|sd| StrokeDash {
                                        array: sd.array.clone(),
                                        offset: sd.offset,
                                    });
                                    self.stroke_path(&p, col, lw, d);
                                }
                            }
                        }
                        for (tx, ty, th, txt) in &pf.texts {
                            let trimmed = txt.trim();
                            if !trimmed.is_empty() {
                                let (wx, wy) = mat.apply(*tx, *ty);
                                let rot = effective_text_rot(0.0, 1.0, &mat);
                                self.draw_text_styled(
                                    trimmed,
                                    wx,
                                    wy,
                                    th.abs().max(1.0) * mat_scale,
                                    rot,
                                    0.85,
                                    0.0,
                                    0.0,
                                    None,
                                    col,
                                );
                            }
                        }
                    } else if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
                        let mut pb = PathBuilder::new();
                        let mut moved = false;
                        for &(bx, by) in &corners {
                            let (wx, wy) = mat.apply(bx, by);
                            let (sx, sy) = self.vp.world_to_pt(wx, wy);
                            if sx.is_finite() && sy.is_finite() {
                                if !moved {
                                    pb.move_to(sx, sy);
                                    moved = true;
                                } else {
                                    pb.line_to(sx, sy);
                                }
                            }
                        }
                        pb.close();
                        if let Some(p) = pb.finish() {
                            self.stroke_path(
                                &p,
                                [138, 152, 172],
                                lw.min(0.45),
                                Some(StrokeDash {
                                    array: vec![3.0, 2.5],
                                    offset: 0.0,
                                }),
                            );
                        }
                        let label = pf
                            .placeholder_label
                            .unwrap_or_else(|| format!("[PROXY: {}]", pf.class_name));
                        let (cx, cy) = mat.apply(0.5 * (x0 + x1), 0.5 * (y0 + y1));
                        let (p0x, p0y) = self.vp.world_to_pt(cx, cy);
                        let (corner_x, corner_y) = {
                            let (wx, wy) = mat.apply(x1, y1);
                            self.vp.world_to_pt(wx, wy)
                        };
                        let box_w_pt = (corner_x - p0x).abs() * 2.0;
                        let box_h_pt = (corner_y - p0y).abs() * 2.0;
                        if box_w_pt >= 24.0 && box_h_pt >= 10.0 {
                            let h_cad = ((box_h_pt * 0.35).clamp(4.0, 9.0) as f64) / self.vp.scale.max(1e-9);
                            self.draw_text_styled(
                                &label,
                                cx,
                                cy,
                                h_cad,
                                0.0,
                                0.85,
                                0.5,
                                0.5,
                                None,
                                [110, 125, 145],
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn draw_coord_grid(&mut self, target_bbox: (f64, f64, f64, f64), divisions: usize) {
        let divs = divisions.clamp(2, 8);
        let grid_col = match self.lut.theme {
            ThemeMode::Dark => [95, 115, 140],
            _ => [180, 192, 206],
        };
        let label_col = match self.lut.theme {
            ThemeMode::Dark => [215, 225, 238],
            _ => [60, 72, 88],
        };
        let (x0, y0, x1, y1) = target_bbox;
        let dx = (x1 - x0).max(1e-6);
        let dy = (y1 - y0).max(1e-6);
        let mut pb = PathBuilder::new();
        for i in 0..=divs {
            let t = i as f64 / divs as f64;
            let gx = x0 + dx * t;
            let gy = y0 + dy * t;
            let (sx, sy_bot) = self.vp.world_to_pt(gx, y0);
            let (_, sy_top) = self.vp.world_to_pt(gx, y1);
            pb.move_to(sx, sy_top);
            pb.line_to(sx, sy_bot);
            let (sx_l, sy) = self.vp.world_to_pt(x0, gy);
            let (sx_r, _) = self.vp.world_to_pt(x1, gy);
            pb.move_to(sx_l, sy);
            pb.line_to(sx_r, sy);
        }
        if let Some(p) = pb.finish() {
            self.stroke_path(
                &p,
                grid_col,
                0.35,
                Some(StrokeDash {
                    array: vec![2.5, 2.5],
                    offset: 0.0,
                }),
            );
        }
        if let Some(font) = self.font.clone() {
            self.surface.set_stroke(None);
            self.surface.set_fill(Some(Fill {
                paint: rgb::Color::new(label_col[0], label_col[1], label_col[2]).into(),
                opacity: NormalizedF32::ONE,
                rule: FillRule::NonZero,
            }));
            for i in 0..=divs {
                let t = i as f64 / divs as f64;
                let gx = x0 + dx * t;
                let gy = y0 + dy * t;
                let (sx, sy_bot) = self.vp.world_to_pt(gx, y0);
                let lx = format!("{:.0}", gx);
                self.surface.draw_text(
                    Point::from_xy((sx - 12.0).max(4.0), (sy_bot + 11.0).min(self.vp.height_pt - 4.0)),
                    font.clone(),
                    7.5,
                    &lx,
                    false,
                    TextDirection::Auto,
                );
                let (sx_l, sy) = self.vp.world_to_pt(x0, gy);
                let ly = format!("{:.0}", gy);
                self.surface.draw_text(
                    Point::from_xy((sx_l - 18.0).max(3.0), sy.clamp(10.0, self.vp.height_pt - 8.0)),
                    font.clone(),
                    7.5,
                    &ly,
                    false,
                    TextDirection::Auto,
                );
            }
        }
    }
}

fn compute_layout_target_bbox(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_map: &XClipMap,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    bbox_opt: Option<(f64, f64, f64, f64)>,
) -> Result<(f64, f64, f64, f64), String> {
    if let Some((x0, y0, x1, y1)) = bbox_opt {
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return Err("InvalidBBox: bbox coordinates must be finite numbers".to_string());
        }
        return Ok((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)));
    }
    let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(ents.len());
    let mut vis_count = 0usize;
    for &e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        vis_count += 1;
        if let Some(eb) =
            entity_bbox_rotated_indexed(doc, e, blk_bboxes, Some(xclip_map), cos_a, sin_a, do_rot)
        {
            boxes.push(eb);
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
        }
    }
    let Some(b) = compute_smart_bbox_rs(&boxes) else {
        return Err("Empty drawing: no drawable bounding box".to_string());
    };
    Ok((b.xmin, b.ymin, b.xmax, b.ymax))
}

#[allow(clippy::too_many_arguments)]
fn render_layout_into_pdf_doc(
    pdf_doc: &mut Document,
    doc: &CadDocument,
    raw_layout: &str,
    label: &str,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    auto_rotate: bool,
    theme: ThemeMode,
    ctb: Option<&CtbMap>,
    bbox_opt: Option<(f64, f64, f64, f64)>,
    font: Option<KrillaFont>,
    coord_grid: bool,
    revcloud_boxes: &[(f64, f64, f64, f64, [u8; 3])],
) -> Result<PdfPageInfo, String> {
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, raw_layout, ents, layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    let mut vis_count = 0usize;
    let mut ps_viewports: Vec<&acadrust::entities::Viewport> = Vec::new();
    let is_paperspace = !raw_layout.eq_ignore_ascii_case("Model");
    for &e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        vis_count += 1;
        if is_paperspace {
            if let EntityType::Viewport(vpe) = e {
                if is_renderable_ps_viewport(vpe) {
                    ps_viewports.push(vpe);
                }
            }
        }
    }

    let xclip_map = XClipMap::from_doc(doc);
    let mut target_bbox = compute_layout_target_bbox(
        doc,
        ents,
        layer_states,
        blk_bboxes,
        &xclip_map,
        cos_a,
        sin_a,
        do_rot,
        bbox_opt,
    )?;

    // Expand bbox with PaperSpace viewport frames when uncropped
    if bbox_opt.is_none() && !ps_viewports.is_empty() {
        for vpe in &ps_viewports {
            let vx0 = vpe.center.x - vpe.width * 0.5;
            let vy0 = vpe.center.y - vpe.height * 0.5;
            let vx1 = vpe.center.x + vpe.width * 0.5;
            let vy1 = vpe.center.y + vpe.height * 0.5;
            target_bbox.0 = target_bbox.0.min(vx0);
            target_bbox.1 = target_bbox.1.min(vy0);
            target_bbox.2 = target_bbox.2.max(vx1);
            target_bbox.3 = target_bbox.3.max(vy1);
        }
    }

    let vp = PdfViewport::from_bbox(target_bbox, do_rot, cos_a, sin_a);
    let mut page = pdf_doc.start_page_with(
        PageSettings::from_wh(vp.width_pt, vp.height_pt)
            .ok_or_else(|| "Invalid PDF page size".to_string())?,
    );
    let mut surface = page.surface();

    // Background fill
    let bg = match theme {
        ThemeMode::Dark => rgb::Color::new(20, 24, 30),
        ThemeMode::Light | ThemeMode::Bw => rgb::Color::new(255, 255, 255),
    };
    let mut bg_pb = PathBuilder::new();
    if let Some(r) = Rect::from_xywh(0.0, 0.0, vp.width_pt, vp.height_pt) {
        bg_pb.push_rect(r);
        if let Some(bg_path) = bg_pb.finish() {
            surface.set_fill(Some(Fill {
                paint: bg.into(),
                opacity: NormalizedF32::ONE,
                rule: FillRule::NonZero,
            }));
            surface.draw_path(&bg_path);
        }
    }

    let lut = PaletteLut::new_with_ctb(theme, ctb);
    let def_t = lut.resolve(Color::Index(7), "0", layer_states, (22, 27, 34));
    let default_rgb = [def_t.0, def_t.1, def_t.2];
    let (lt_dashes, lt_by_handle) = build_linetype_tables(doc);
    let ltscale_global = if doc.header.linetype_scale.is_finite() && doc.header.linetype_scale > 1e-6 {
        doc.header.linetype_scale
    } else {
        1.0
    };
    let mut stack = HashSet::new();

    let (drawn, text_drawn) = {
        let mut ctx = PdfCtx {
            doc,
            layer_states,
            text_styles: build_text_style_map(doc),
            text_style_fonts: build_text_style_font_map(doc),
            xclip_map: &xclip_map,
            lt_dashes,
            lt_by_handle,
            ltscale_global,
            lut,
            vp,
            surface: &mut surface,
            font,
            base_lw: if vis_count > 60_000 { 0.26 } else { 0.36 },
            skip_hatch: vis_count > 250_000,
            subpixel_cull: vis_count > 60_000,
            vp_frozen_layers: HashSet::new(),
            drawn: 0,
            text_drawn: 0,
        };

        // 1. Render PaperSpace VIEWPORTs first (clipped to each viewport paper rect)
        if !ps_viewports.is_empty() {
            if let Some(msp_br) = doc.block_records.get("*Model_Space") {
                let msp_ents = layout_entities(doc, msp_br.handle);
                for vpe in &ps_viewports {
                    let vx0 = vpe.center.x - vpe.width * 0.5;
                    let vy0 = vpe.center.y - vpe.height * 0.5;
                    let vx1 = vpe.center.x + vpe.width * 0.5;
                    let vy1 = vpe.center.y + vpe.height * 0.5;
                    let (px0, py0) = ctx.vp.world_to_pt(vx0, vy0);
                    let (px1, py1) = ctx.vp.world_to_pt(vx1, vy1);
                    let Some(clip_rect) = Rect::from_ltrb(
                        px0.min(px1),
                        py0.min(py1),
                        px0.max(px1),
                        py0.max(py1),
                    ) else {
                        continue;
                    };
                    let mut cpb = PathBuilder::new();
                    cpb.push_rect(clip_rect);
                    let Some(clip_path) = cpb.finish() else {
                        continue;
                    };
                    ctx.vp_frozen_layers.clear();
                    for fh in &vpe.frozen_layers {
                        if let Some(ly) = doc.layers.iter().find(|l| l.handle == *fh) {
                            ctx.vp_frozen_layers.insert(ly.name.to_ascii_lowercase());
                        }
                    }
                    ctx.surface.push_clip_path(&clip_path, &FillRule::NonZero);
                    let vp_mat = viewport_model_to_paper_mat(vpe);
                    let old_cull = ctx.subpixel_cull;
                    ctx.subpixel_cull = msp_ents.len() > 60_000;
                    for &me in &msp_ents {
                        ctx.draw_entity(me, vp_mat, default_rgb, "continuous", "", 0, &mut stack);
                    }
                    ctx.subpixel_cull = old_cull;
                    ctx.surface.pop();
                    ctx.vp_frozen_layers.clear();
                }
            }
        }

        // 2. Render active layout entities
        for &e in ents {
            if !entity_is_visible(e, layer_states) {
                continue;
            }
            if let Some(eb) = entity_bbox_rotated_indexed(
                doc,
                e,
                blk_bboxes,
                Some(&xclip_map),
                cos_a,
                sin_a,
                do_rot,
            ) {
                if !vp.box_intersects(eb) {
                    continue;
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
                    && (eb.2 - eb.0) * vp.scale < 0.25
                    && (eb.3 - eb.1) * vp.scale < 0.25
                {
                    continue;
                }
            }
            ctx.draw_entity(e, Mat2D::identity(), default_rgb, "continuous", "", 0, &mut stack);
        }

        // 3. Optional wavy scalloped revision cloud overlays (for `diff --pdf`)
        for &(rx0, ry0, rx1, ry1, rgb_col) in revcloud_boxes {
            let (px0, py0) = ctx.vp.world_to_pt(rx0, ry0);
            let (px1, py1) = ctx.vp.world_to_pt(rx1, ry1);
            let lx = px0.min(px1) - 5.0;
            let rx = px0.max(px1) + 5.0;
            let ty = py0.min(py1) - 5.0;
            let by = py0.max(py1) + 5.0;
            let cloud_pts = crate::render::scalloped_revcloud_pts(lx, ty, rx, by);
            if cloud_pts.len() >= 3 {
                let mut pb = PathBuilder::new();
                pb.move_to(cloud_pts[0].0, cloud_pts[0].1);
                for &(cx, cy) in &cloud_pts[1..] {
                    pb.line_to(cx, cy);
                }
                pb.close();
                if let Some(p) = pb.finish() {
                    ctx.fill_path(&p, rgb_col, 0.12, FillRule::NonZero);
                    ctx.stroke_path(&p, rgb_col, 1.35, None);
                }
            }
        }

        // 4. Optional CAD coordinate grid
        if coord_grid {
            ctx.draw_coord_grid(target_bbox, 4);
        }

        (ctx.drawn, ctx.text_drawn)
    };

    surface.finish();
    page.finish();

    Ok(PdfPageInfo {
        layout: decode_cad_text_rs(raw_layout),
        label: label.to_string(),
        width_pt: vp.width_pt,
        height_pt: vp.height_pt,
        bbox: [target_bbox.0, target_bbox.1, target_bbox.2, target_bbox.3],
        visible_entities: vis_count,
        drawn_primitives: drawn,
        text_drawn,
    })
}

fn parse_theme(s: &str) -> ThemeMode {
    match s.to_ascii_lowercase().as_str() {
        "dark" | "black" => ThemeMode::Dark,
        "bw" | "mono" | "monochrome" => ThemeMode::Bw,
        _ => ThemeMode::Light,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn export_pdf_impl(
    path_str: &str,
    out_path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme_str: &str,
    bbox_opt: Option<(f64, f64, f64, f64)>,
    font_path: Option<&str>,
    ctb_path: Option<&str>,
    coord_grid: bool,
) -> Result<PdfExportOutcome, String> {
    let (doc, _probe, doc_hit) = load_cached_doc(Path::new(path_str))?;
    let layer_states = build_layer_states(&doc);
    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
    let theme = parse_theme(theme_str);
    let ctb = match ctb_path {
        Some(p) if !p.trim().is_empty() => Some(parse_ctb_file(Path::new(p))),
        _ => None,
    };
    let font = load_krilla_font(font_path);
    let mut pdf_doc = Document::new();
    let mut pages = Vec::new();

    if layout_arg.eq_ignore_ascii_case("all") {
        let all_layouts = collect_layouts(&doc);
        for (raw_name, br_h) in all_layouts {
            let ents = layout_entities(&doc, br_h);
            let has_vis = ents.iter().any(|e| entity_is_visible(e, &layer_states));
            if !has_vis {
                continue;
            }
            let decoded = decode_cad_text_rs(&raw_name);
            if let Ok(info) = render_layout_into_pdf_doc(
                &mut pdf_doc,
                &doc,
                &raw_name,
                &decoded,
                &ents,
                &layer_states,
                &blk_bboxes,
                auto_rotate,
                theme,
                ctb.as_ref(),
                None,
                font.clone(),
                coord_grid,
                &[],
            ) {
                pages.push(info);
            }
        }
        if pages.is_empty() {
            return Err("No non-empty layouts found for --layout all".to_string());
        }
    } else {
        let (raw_layout, _br_h, ents, _summaries) =
            resolve_active_layout(&doc, layout_arg, &layer_states)?;
        let decoded = decode_cad_text_rs(&raw_layout);
        let info = render_layout_into_pdf_doc(
            &mut pdf_doc,
            &doc,
            &raw_layout,
            &decoded,
            &ents,
            &layer_states,
            &blk_bboxes,
            auto_rotate,
            theme,
            ctb.as_ref(),
            bbox_opt,
            font,
            coord_grid,
            &[],
        )?;
        pages.push(info);
    }

    let pdf_bytes = pdf_doc
        .finish()
        .map_err(|e| format!("krilla PDF finalize failed: {e:?}"))?;
    let out_p = Path::new(out_path_str);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(out_p, &pdf_bytes).map_err(|e| format!("Failed writing PDF: {e}"))?;
    let size_kb = (pdf_bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    let total_pages = pages.len();
    Ok(PdfExportOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        pages,
        total_pages,
        size_kb,
        doc_cache_hit: doc_hit,
    })
}

/// Export multiple frame bounding boxes from one layout into a multi-page vector PDF.
#[allow(clippy::too_many_arguments)]
pub fn export_pdf_frames(
    path_str: &str,
    out_path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme_str: &str,
    frames: &[(String, (f64, f64, f64, f64))],
    font_path: Option<&str>,
    ctb_path: Option<&str>,
) -> Result<PdfExportOutcome, String> {
    let (doc, _probe, doc_hit) = load_cached_doc(Path::new(path_str))?;
    let layer_states = build_layer_states(&doc);
    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
    let (raw_layout, _br_h, ents, _summaries) =
        resolve_active_layout(&doc, layout_arg, &layer_states)?;
    let theme = parse_theme(theme_str);
    let ctb = match ctb_path {
        Some(p) if !p.trim().is_empty() => Some(parse_ctb_file(Path::new(p))),
        _ => None,
    };
    let font = load_krilla_font(font_path);
    let mut pdf_doc = Document::new();
    let mut pages = Vec::with_capacity(frames.len());

    for (label, bbox) in frames {
        let info = render_layout_into_pdf_doc(
            &mut pdf_doc,
            &doc,
            &raw_layout,
            label,
            &ents,
            &layer_states,
            &blk_bboxes,
            auto_rotate,
            theme,
            ctb.as_ref(),
            Some(*bbox),
            font.clone(),
            false,
            &[],
        )?;
        pages.push(info);
    }

    let pdf_bytes = pdf_doc
        .finish()
        .map_err(|e| format!("krilla PDF finalize failed: {e:?}"))?;
    let out_p = Path::new(out_path_str);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(out_p, &pdf_bytes).map_err(|e| format!("Failed writing PDF: {e}"))?;
    let size_kb = (pdf_bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    let total_pages = pages.len();
    Ok(PdfExportOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        pages,
        total_pages,
        size_kb,
        doc_cache_hit: doc_hit,
    })
}

/// Export a revision-diff redline vector PDF (drawing B + highlighted revcloud boxes).
#[allow(clippy::too_many_arguments)]
pub fn export_diff_redline_pdf(
    path_b: &str,
    out_path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme_str: &str,
    revcloud_boxes: &[(f64, f64, f64, f64, [u8; 3])],
    font_path: Option<&str>,
) -> Result<PdfExportOutcome, String> {
    let (doc, _probe, doc_hit) = load_cached_doc(Path::new(path_b))?;
    let layer_states = build_layer_states(&doc);
    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
    let (raw_layout, _br_h, ents, _summaries) =
        resolve_active_layout(&doc, layout_arg, &layer_states)?;
    let theme = parse_theme(theme_str);
    let font = load_krilla_font(font_path);
    let mut pdf_doc = Document::new();
    let info = render_layout_into_pdf_doc(
        &mut pdf_doc,
        &doc,
        &raw_layout,
        "DIFF_REDLINE",
        &ents,
        &layer_states,
        &blk_bboxes,
        auto_rotate,
        theme,
        None,
        None,
        font,
        false,
        revcloud_boxes,
    )?;
    let pdf_bytes = pdf_doc
        .finish()
        .map_err(|e| format!("krilla diff PDF finalize failed: {e:?}"))?;
    let out_p = Path::new(out_path_str);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(out_p, &pdf_bytes).map_err(|e| format!("Failed writing diff PDF: {e}"))?;
    let size_kb = (pdf_bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    Ok(PdfExportOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        pages: vec![info],
        total_pages: 1,
        size_kb,
        doc_cache_hit: doc_hit,
    })
}
