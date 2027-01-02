//! Pure-Rust Pixel-Space Label Box Exporter (`--labels-json`) and
//! Layer-Grouped Vector SVG Exporter (`export_svg`).
//!
//! Powered directly by the single unified `RichSceneIR` frontend (`rich_ir::normalize`) —
//! zero duplicated CAD entity walkers, automatically inheriting `SORTENTSTABLE` draw order,
//! XREF, XCLIP, non-rectangular VPCLIP, complex linetypes, `explode()`, and SHX font styles.

mod wipeout;

use crate::render::{
    clamp_wide_stroke_mul, load_cached_doc, load_font, resolve_linetype_dash_vector,
    LinetypeScaleCtx, PaletteLut, StrokeStyle, TextPlacement, ThemeMode,
};
use crate::rich_ir::{
    build_rich_scene_ir_prepared_with_font, PreparedLayout, RichBuildOptions, RichFillRule,
    RichPrimitive, RichSceneIR, StyleEntry,
};
pub(crate) use crate::render::{PixelProjector, Viewport as SvgViewport};
use crate::lazy_font::{GlyphMetrics as Metrics, LazyFont as Font};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Public Output Structs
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

/// Outcome returned by [`export_labels_json`].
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

/// Outcome returned by [`export_svg`].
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
    pub unsupported_count: usize,
    pub unsupported_kinds: Vec<String>,
    pub recommend_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_source: Option<String>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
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

impl SvgViewport {
    #[inline]
    fn to_svg_px(&self, wx: f64, wy: f64) -> (f64, f64) {
        let (px, py) = self.to_px_f64(wx, wy);
        (px.clamp(-100_000.0, 100_000.0), py.clamp(-100_000.0, 100_000.0))
    }
}

/// Pixel-space [`crate::render::ClipChainCuller`]: `--labels-json` and SVG `<text>` keep or
/// drop text by the same clip polygons and the same half-pixel sliver rule (#1426).
type LabelClipper<'a> = crate::render::ClipChainCuller<'a, &'a SvgViewport>;

impl LabelClipper<'_> {
    /// The unrounded part of a screen box inside the canvas and every clip of
    /// `clip_id`, however thin. `None` only when no part of it reaches the image.
    ///
    /// Occlusion must see every sliver: a run clipped to 0.3 px is still ink,
    /// and treating it like a run off screen would let a WIPEOUT over the other
    /// runs certify the whole label as hidden (#1469). Only [`LabelMeasurer::build_item`]
    /// applies the space's minimum visible extent, to decide what is exported.
    fn visible_box(
        &self,
        screen_box: (f64, f64, f64, f64),
        clip_id: Option<u32>,
    ) -> Option<[f64; 4]> {
        let (raw_x0, raw_y0, raw_x1, raw_y1) = screen_box;
        if !(raw_x0.is_finite() && raw_y0.is_finite() && raw_x1.is_finite() && raw_y1.is_finite()) {
            return None;
        }
        let vp: &SvgViewport = self.space();
        let wf = vp.width as f64;
        let hf = vp.height as f64;
        let canvas = [
            raw_x0.clamp(0.0, wf),
            raw_y0.clamp(0.0, hf),
            raw_x1.clamp(0.0, wf),
            raw_y1.clamp(0.0, hf),
        ];
        self.visible_part(canvas, clip_id)
    }
}

// ---------------------------------------------------------------------------
// XML / Formatting Helpers
// ---------------------------------------------------------------------------

#[inline]
fn is_valid_xml10_char(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\r' | '\u{0020}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}'
    )
}

/// Escapes XML 1.0 special characters (including attribute whitespace `\t`/`\n`/`\r`)
/// and strips all XML 1.0 forbidden characters (C0 controls, U+FFFE, U+FFFF) (#5.9).
pub fn escape_xml(s: &str) -> String {
    if !s.chars().any(|c| {
        matches!(c, '&' | '<' | '>' | '"' | '\'' | '\t' | '\n' | '\r') || !is_valid_xml10_char(c)
    }) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c if !is_valid_xml10_char(c) => {}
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
    let mut r = (v * 100.0).round() / 100.0;
    if r == 0.0 {
        r = 0.0; // avoid "-0"
    }
    if (r - r.round()).abs() < 1e-6 {
        format!("{}", r.round() as i64)
    } else {
        let s = format!("{:.2}", r);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Append a compact SVG path subpath (`M`, `H`, `V`, `L`, `Z`) with consecutive
/// duplicate quantized coordinates removed. Returns `true` if a non-degenerate
/// subpath (>= 2 distinct quantized vertices) was emitted.
fn push_compact_svg_subpath(d: &mut String, pts: &[(f64, f64)], closed: bool) -> bool {
    let mut prev_q: Option<(i64, i64)> = None;
    let mut distinct: Vec<(i64, i64, f64, f64)> = Vec::with_capacity(pts.len());
    for &(px, py) in pts {
        if !px.is_finite() || !py.is_finite() {
            continue;
        }
        let qx = (px * 100.0).round() as i64;
        let qy = (py * 100.0).round() as i64;
        if prev_q == Some((qx, qy)) {
            continue;
        }
        prev_q = Some((qx, qy));
        distinct.push((qx, qy, qx as f64 / 100.0, qy as f64 / 100.0));
    }
    if closed && distinct.len() >= 2 && distinct.first().map(|p| (p.0, p.1)) == distinct.last().map(|p| (p.0, p.1)) {
        distinct.pop();
    }
    if distinct.len() < 2 {
        return false;
    }
    let (mut lx, mut ly, x0, y0) = distinct[0];
    let _ = write!(d, "M{} {}", fmt_coord(x0), fmt_coord(y0));
    for &(qx, qy, px, py) in &distinct[1..] {
        if qy == ly {
            let _ = write!(d, "H{}", fmt_coord(px));
        } else if qx == lx {
            let _ = write!(d, "V{}", fmt_coord(py));
        } else {
            let _ = write!(d, "L{} {}", fmt_coord(px), fmt_coord(py));
        }
        lx = qx;
        ly = qy;
    }
    if closed {
        d.push('Z');
    }
    true
}

#[inline]
fn fmt_hex(rgb: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2)
}

fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!("Failed to create output directory {}: {e}", parent.display())
            })?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 1. Pixel-Space Label Box Exporter (consumes `RichSceneIR`)
// ---------------------------------------------------------------------------

/// Strongly-typed options for vector SVG export ([`export_svg`]).
#[derive(Clone, Copy)]
pub struct SvgExportOpts<'a> {
    pub path: &'a str,
    pub out_svg_path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox_override: Option<(f64, f64, f64, f64)>,
    pub max_px: u32,
    pub ctb_path: Option<&'a str>,
    pub layers: Option<&'a [String]>,
    pub font_path: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
}

/// Strongly-typed options for pure-memory vector SVG export ([`export_svg_to_vec`]).
#[derive(Clone, Copy)]
pub struct SvgExportMemOpts<'a> {
    pub path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox_override: Option<(f64, f64, f64, f64)>,
    pub max_px: u32,
    pub ctb_path: Option<&'a str>,
    pub layers: Option<&'a [String]>,
    pub font_path: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
}

impl<'a> From<&SvgExportOpts<'a>> for SvgExportMemOpts<'a> {
    fn from(opts: &SvgExportOpts<'a>) -> Self {
        Self {
            path: opts.path,
            layout: opts.layout,
            auto_rotate: opts.auto_rotate,
            theme: opts.theme,
            bbox_override: opts.bbox_override,
            max_px: opts.max_px,
            ctb_path: opts.ctb_path,
            layers: opts.layers,
            font_path: opts.font_path,
            shx_dir: opts.shx_dir,
        }
    }
}

/// Strongly-typed options for pixel-space label JSON export ([`export_labels_json`]).
#[derive(Clone, Copy)]
pub struct SvgLabelOpts<'a> {
    pub path: &'a str,
    pub out_json_path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub bbox_override: Option<(f64, f64, f64, f64)>,
    pub rendered_width: u32,
    pub rendered_height: u32,
    pub rendered_bbox: [f64; 4],
    pub layers: Option<&'a [String]>,
    pub font_path: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
}

/// Internal options for exporting labels directly from an already-built `RichSceneIR`.
pub(crate) struct LabelSceneExportOpts<'a> {
    pub(crate) out_json_path: &'a str,
    pub(crate) ir: &'a RichSceneIR,
    pub(crate) vp: SvgViewport,
    pub(crate) rendered_dims: (u32, u32),
    pub(crate) rendered_bbox: [f64; 4],
    pub(crate) font: Option<Arc<Font>>,
    pub(crate) shx_registry: Arc<crate::shx_font::ShxFontRegistry>,
    pub(crate) allow_overwrite: bool,
}

struct LabelCandidate<'a> {
    text: String,
    etype: &'a str,
    layer: String,
    handle: Option<String>,
    anchor_world: [f64; 2],
    screen_box: (f64, f64, f64, f64),
    height_world: f64,
    clip_id: Option<u32>,
}

struct SvgFillStyle<'a> {
    rgb: (u8, u8, u8),
    alpha_u8: u8,
    fill_rule: RichFillRule,
    gradient: Option<&'a crate::rich_ir::GradientFillMeta>,
}

struct LabelMeasurer<'a> {
    vp: &'a SvgViewport,
    shx_registry: Arc<crate::shx_font::ShxFontRegistry>,
    font: Option<Arc<Font>>,
    /// TTF fallbacks for SHX-missing chars, loaded on the first SHX run like the raster's.
    fallback_fonts: Option<Vec<Arc<Font>>>,
    glyph_metrics_cache: HashMap<(char, u16), Metrics>,
}

impl<'a> LabelMeasurer<'a> {
    fn measure_line_screen_bbox(
        &mut self,
        placement: &TextPlacement<'_>,
    ) -> Option<(f64, f64, f64, f64)> {
        let TextPlacement {
            text,
            anchor_world: [wx, wy],
            height_world,
            rot_rad,
            width_factor,
            align_x,
            align_y,
            primary_font,
            big_font,
            ..
        } = *placement;
        if text.is_empty() {
            return None;
        }
        let h_abs = height_world.abs();
        let greeked = crate::render::raster_greeks_text(
            crate::rich_ir::text_layout::screen_em_px(h_abs, self.vp.scale),
        );
        if !primary_font.is_empty() || !big_font.is_empty() {
            // Same layout (tab expansion, TTF/fallback advances for SHX-missing chars) the
            // PNG's `draw_text_with_shx` strokes, so run width, alignment shift and the
            // greeking bar agree; `None` falls through to the TTF path exactly like the PNG.
            let fallbacks = self
                .fallback_fonts
                .get_or_insert_with(|| crate::render::load_fallback_fonts(None));
            if let Some(hybrid) = crate::render::layout_shx_for_raster(
                &self.shx_registry,
                placement,
                self.font.as_deref(),
                fallbacks,
            ) {
                if greeked {
                    return self.greeking_bar_screen_bbox(placement, hybrid.total_width);
                }
                return self.shx_layout_screen_bbox(placement, &hybrid);
            }
        }

        let font = Arc::clone(self.font.as_ref()?);
        if greeked {
            let total_w = crate::render::greeking_ttf_width_world(&font, text, h_abs, width_factor);
            return self.greeking_bar_screen_bbox(placement, total_w);
        }
        let px_h = (crate::rich_ir::text_layout::screen_em_px(h_abs, self.vp.scale) as f32).clamp(3.0, 112.0);
        let quant_h = (px_h.round() as u16).clamp(3, 112);
        let wf = crate::rich_ir::text_layout::horizontal_scale(width_factor);
        let (base_x_f64, base_y_f64) = self.vp.to_svg_px(wx, wy);
        if !base_x_f64.is_finite() || !base_y_f64.is_finite() {
            return None;
        }
        let base_x = base_x_f64 as f32;
        let base_y = base_y_f64 as f32;

        let eff_rot = self.vp.screen_text_rot_rad(rot_rad);
        let rotated = eff_rot.abs() > 0.02;
        let cos_r = eff_rot.cos() as f32;
        let sin_r = eff_rot.sin() as f32;

        let chars = crate::render::expand_single_line_tabs(text, 512);
        if chars.is_empty() {
            return None;
        }

        let mut total_w = 0.0f32;
        let cad_adv = |i, adv| crate::rich_ir::text_layout::pixel_advance(&chars, i, adv, quant_h, wf);
        for (i, &ch) in chars.iter().enumerate() {
            let m = *self
                .glyph_metrics_cache
                .entry((ch, quant_h))
                .or_insert_with(|| font.metrics(ch, quant_h as f32));
            total_w += cad_adv(i, m.advance_width);
        }

        let mut pen_x = -total_w * align_x;
        let y_shift = px_h * 0.85 * align_y;
        let mut lx_min = pen_x;
        let mut lx_max = pen_x + total_w;
        let mut ly_min = f32::INFINITY;
        let mut ly_max = f32::NEG_INFINITY;
        for (i, &ch) in chars.iter().enumerate() {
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
            pen_x += cad_adv(i, m.advance_width);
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

    /// Screen box of a legible SHX run laid out by [`crate::render::layout_shx_for_raster`]:
    /// its strokes plus the TTF spans the PNG draws for SHX-missing chars.
    fn shx_layout_screen_bbox(
        &mut self,
        placement: &TextPlacement<'_>,
        hybrid: &crate::shx_font::ShxHybridLayout,
    ) -> Option<(f64, f64, f64, f64)> {
        let TextPlacement { anchor_world: [wx, wy], height_world, rot_rad, align_x, align_y, .. } = *placement;
        let h_abs = height_world.abs();
        let total_w = hybrid.total_width;
        let dx = -total_w * (align_x as f64);
        let dy = -h_abs * (align_y as f64);
        let cr = rot_rad.cos();
        let sr = rot_rad.sin();
        let mut sx0 = f64::INFINITY;
        let mut sy0 = f64::INFINITY;
        let mut sx1 = f64::NEG_INFINITY;
        let mut sy1 = f64::NEG_INFINITY;
        for poly in &hybrid.polylines {
            for &(lx, ly) in poly {
                let rx = lx + dx;
                let ry = ly + dy;
                let (px, py) =
                    self.vp.to_svg_px(wx + rx * cr - ry * sr, wy + rx * sr + ry * cr);
                if px.is_finite() && py.is_finite() {
                    sx0 = sx0.min(px);
                    sy0 = sy0.min(py);
                    sx1 = sx1.max(px);
                    sy1 = sy1.max(py);
                }
            }
        }
        if !sx0.is_finite() && total_w > 0.0 {
            for (lx, ly) in [
                (dx, dy),
                (dx + total_w, dy),
                (dx + total_w, dy + h_abs),
                (dx, dy + h_abs),
            ] {
                let (px, py) =
                    self.vp.to_svg_px(wx + lx * cr - ly * sr, wy + lx * sr + ly * cr);
                if px.is_finite() && py.is_finite() {
                    sx0 = sx0.min(px);
                    sy0 = sy0.min(py);
                    sx1 = sx1.max(px);
                    sy1 = sy1.max(py);
                }
            }
        }
        let mut out = (sx0.is_finite() && sy0.is_finite())
            .then(|| (sx0 - 1.0, sy0 - 1.0, sx1 + 1.0, sy1 + 1.0));
        // The PNG draws SHX-missing runs as TTF spans at their layout offsets.
        for span in &hybrid.fallback_spans {
            let rx = dx + span.x_offset;
            let span_pl = TextPlacement {
                text: &span.text,
                anchor_world: [wx + rx * cr - dy * sr, wy + rx * sr + dy * cr],
                align_x: 0.0,
                align_y: 0.0,
                primary_font: "",
                big_font: "",
                underlined: false,
                ..*placement
            };
            if let Some(b) = self.measure_line_screen_bbox(&span_pl) {
                out = Some(match out {
                    Some(a) => (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)),
                    None => b,
                });
            }
        }
        out
    }

    /// Box of the greeking bar the raster strokes for a sub-legibility run, or `None`
    /// when the raster draws nothing for it (cap < 0.15 px, run < 1 px wide, alpha 0),
    /// so a label exists exactly when the PNG has ink for it (#1366).
    fn greeking_bar_screen_bbox(
        &self,
        placement: &TextPlacement<'_>,
        total_w_world: f64,
    ) -> Option<(f64, f64, f64, f64)> {
        let (p0, p1, bar_w_px, _) =
            crate::render::compute_text_greeking_bar(placement, total_w_world, self.vp.scale)?;
        let (x0, y0) = self.vp.to_svg_px(p0[0], p0[1]);
        let (x1, y1) = self.vp.to_svg_px(p1[0], p1[1]);
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return None;
        }
        let pad = f64::from(bar_w_px);
        Some((x0.min(x1) - pad, y0.min(y1) - pad, x0.max(x1) + pad, y0.max(y1) + pad))
    }

    fn build_item(
        &self,
        cand: LabelCandidate<'_>,
        clipper: &LabelClipper<'_>,
    ) -> Option<PixelLabelItem> {
        let LabelCandidate {
            text,
            etype,
            layer,
            handle,
            anchor_world,
            screen_box,
            height_world,
            clip_id,
        } = cand;
        if text.is_empty() {
            return None;
        }
        // Same box and the same space-owned half-pixel floor as SVG `<text>` culling
        // (#1426); `visible_box` itself keeps thinner slivers for occlusion (#1469).
        let [px0, py0, px1, py1] = clipper.visible_box(screen_box, clip_id)?;
        let min_px = crate::render::ClipSpace::min_visible_extent(self.vp);
        if px1 - px0 < min_px || py1 - py0 < min_px {
            return None;
        }
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        let r4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
        // Glyph runs are rasterised at no less than 3 px; greeked runs keep their true em height.
        let em_px = crate::rich_ir::text_layout::screen_em_px(height_world, self.vp.scale);
        let h_px = if crate::render::raster_greeks_text(em_px) { em_px } else { em_px.clamp(3.0, 112.0) };
        Some(PixelLabelItem {
            text,
            etype: etype.to_string(),
            layer,
            handle,
            world_xy: [r2(anchor_world[0]), r2(anchor_world[1])],
            pixel_bbox: [r2(px0), r2(py0), r2(px1), r2(py1)],
            norm_bbox: [
                r4((px0 / wf).clamp(0.0, 1.0)),
                r4((py0 / hf).clamp(0.0, 1.0)),
                r4((px1 / wf).clamp(0.0, 1.0)),
                r4((py1 / hf).clamp(0.0, 1.0)),
            ],
            height_px: r2(h_px),
        })
    }
}

/// Return `true` iff `out_path` is an existing regular file previously written by
/// this labels JSON exporter (`labels` array, `label_count`, and `cad_bbox`).
pub(crate) fn is_existing_labels_json_export(out_path: &Path) -> bool {
    let is_regular = fs::metadata(out_path).map(|m| m.is_file()).unwrap_or(false);
    if !is_regular {
        return false;
    }
    fs::read_to_string(out_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .map(|v| {
            v.get("labels").and_then(|l| l.as_array()).is_some()
                && v.get("label_count").is_some()
                && v.get("cad_bbox").is_some()
        })
        .unwrap_or(false)
}

/// Preflight guard for the labels JSON output path.
///
/// Never clobber a pre-existing file that is not itself a labels JSON export unless
/// `allow_overwrite` is explicitly set (MCP `overwrite: true`): `labels_json` paths come
/// from MCP/CLI callers and an existing unrelated file (user data) must not be silently
/// overwritten. Re-writing a file this exporter previously produced is allowed idempotently.
/// Non-file targets (directories, sockets, block devices) and unwritable parent directories
/// are rejected up front before any image render or write occurs.
pub(crate) fn check_labels_out_writable(
    out_path: &Path,
    allow_overwrite: bool,
) -> Result<(), String> {
    if out_path.as_os_str().is_empty() {
        return Err(
            "InvalidArgs: InvalidArgument: labels_json path must not be empty".to_string(),
        );
    }
    if !out_path.exists() {
        if fs::symlink_metadata(out_path).is_ok() && !allow_overwrite {
            return Err(format!(
                "InvalidArgs: FileExists: OutputExists: refusing to overwrite existing symlink {}; choose another path or delete it first",
                out_path.display()
            ));
        }
        let mut cur = out_path.parent();
        let anc = loop {
            match cur {
                None => break Path::new("."),
                Some(p) if p.as_os_str().is_empty() => break Path::new("."),
                Some(p) if p.exists() => break p,
                Some(p) => cur = p.parent(),
            }
        };
        let anc_meta = fs::metadata(anc).map_err(|e| {
            format!(
                "InvalidArgs: OutputNotWritable: labels_json parent directory {} is not accessible: {e}",
                anc.display()
            )
        })?;
        if !anc_meta.is_dir() {
            return Err(format!(
                "InvalidArgs: OutputNotWritable: labels_json parent path {} is not a directory",
                anc.display()
            ));
        }
        tempfile::NamedTempFile::new_in(anc).map_err(|e| {
            format!(
                "InvalidArgs: OutputNotWritable: labels_json output directory {} is not writable: {e}",
                anc.display()
            )
        })?;
        return Ok(());
    }

    // Only inspect regular files: opening a FIFO for reading can block forever
    // (a pipe with a consumer waits for its writer), and streaming labels JSON
    // into a pipe or /dev/null-style sink is a legitimate export target. Symlinks
    // are followed, so a link to a regular victim file stays protected. Targets
    // that can never accept a file write — directories, sockets, block devices —
    // are rejected here instead of failing the export after the caller's image
    // has already been rewritten.
    let meta = fs::metadata(out_path).ok();
    let is_regular = meta.as_ref().map(|m| m.is_file()).unwrap_or(false);
    if !is_regular {
        let writable_sink = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileTypeExt;
                meta.as_ref()
                    .map(|m| m.file_type().is_fifo() || m.file_type().is_char_device())
                    .unwrap_or(false)
            }
            #[cfg(not(unix))]
            {
                false
            }
        };
        if writable_sink {
            return Ok(());
        }
        return Err(format!(
            "InvalidArgs: OutputExists: refusing to overwrite existing file {} because it is not a writable file target; choose another path or delete it first",
            out_path.display()
        ));
    }
    let overwrite_ok = allow_overwrite || is_existing_labels_json_export(out_path);
    if !overwrite_ok {
        return Err(format!(
            "InvalidArgs: FileExists: OutputExists: refusing to overwrite existing file {} because it is not a labels JSON export; choose another path or delete it first",
            out_path.display()
        ));
    }
    fs::OpenOptions::new()
        .write(true)
        .open(out_path)
        .map_err(|e| {
            format!(
                "InvalidArgs: OutputNotWritable: labels_json target {} is not writable: {e}",
                out_path.display()
            )
        })?;
    Ok(())
}

/// Export pixel-space bounding boxes using the exact same framing, viewport projection,
/// layer filter, TTF font, and SHX directory as `render::render_scene`.
pub fn export_labels_json(label_opts: &SvgLabelOpts<'_>) -> Result<LabelsExportOutcome, String> {
    let SvgLabelOpts {
        path: path_str,
        out_json_path,
        layout: layout_arg,
        auto_rotate,
        bbox_override,
        rendered_width,
        rendered_height,
        rendered_bbox,
        layers,
        font_path,
        shx_dir,
    } = *label_opts;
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
    check_labels_out_writable(Path::new(out_json_path), false)?;

    let path = Path::new(path_str);
    let (doc, _probe, _doc_hit) = load_cached_doc(path)?;
    let prepared = PreparedLayout::prepare_render(&doc, path, layout_arg, crate::rich_ir::normalize::RenderFrame {
        auto_rotate, need_bbox: bbox_override.is_none(), shx_dir,
    })?;
    let target_bbox = prepared.framed_bbox(bbox_override).ok_or_else(|| {
        "EmptyFile: no drawable entities or non-empty bounding box in layout".to_string()
    })?;
    let scene_bbox = if let Some(b) = bbox_override {
        [b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3)]
    } else if let Some(sb) = prepared.smart_bbox {
        [sb.0, sb.1, sb.2, sb.3]
    } else {
        rendered_bbox
    };
    let max_px = rendered_width.max(rendered_height);
    let vp = SvgViewport::new(target_bbox, max_px, prepared.ucs_deg);

    let layer_filter = layers.and_then(|ls| {
        let s: std::collections::HashSet<String> = ls
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        if s.is_empty() { None } else { Some(s) }
    });
    let opts = RichBuildOptions {
        px_per_unit: vp.scale,
        cull_bbox: None,
        view_span_world: ((vp.width.max(vp.height) as f64) / vp.scale.max(1e-9)) * 2.0,
        allow_subpixel_cull: false,
        allow_mega_guard: false,
        text_only: true,
        expand_complex_linetypes: false,
        generate_hatch_patterns: false,
        decode_rasters: false,
        shx_dir: shx_dir.map(|s| s.to_string()),
        layer_filter,
        include_nonplot: false,
        skip_acis_wireframe: false,
        shaded_3d_handles: None,
        allow_raster_lod: false,
    };
    let font = load_font(font_path);
    let ir = build_rich_scene_ir_prepared_with_font(&doc, path, &prepared, &opts, font.as_deref());
    ir.check_publish_limits()?;

    export_labels_from_scene_opts(LabelSceneExportOpts {
        out_json_path,
        ir: &ir,
        vp,
        rendered_dims: (vp.width, vp.height),
        rendered_bbox: scene_bbox,
        font,
        shx_registry: crate::shx_font::ShxFontRegistry::for_code_page(
            &crate::render::cached_shx_registry_for_drawing(shx_dir.map(Path::new), Some(Path::new(path_str))),
            &doc.header.code_page,
        ),
        allow_overwrite: false,
    })
}

struct PendingGroup {
    text: String,
    etype: &'static str,
    layer: String,
    handle: Option<String>,
    anchor_world: [f64; 2],
    height_world: f64,
    clip_id: Option<u32>,
    visible_runs: Vec<[f64; 4]>,
    box_acc: (f64, f64, f64, f64),
}

fn flush_pending_group(
    pending: Option<(u32, PendingGroup)>,
    measurer: &LabelMeasurer<'_>,
    clipper: &LabelClipper<'_>,
    out: &mut wipeout::DrawnLabels,
) {
    let Some((_, g)) = pending else { return };
    if !(g.box_acc.0.is_finite() && g.box_acc.1.is_finite()) {
        return;
    }
    if let Some(item) = measurer.build_item(
        LabelCandidate {
            text: g.text,
            etype: g.etype,
            layer: g.layer,
            handle: g.handle,
            anchor_world: g.anchor_world,
            screen_box: g.box_acc,
            height_world: g.height_world,
            clip_id: g.clip_id,
        },
        clipper,
    ) {
        let whole = || clipper.visible_box(g.box_acc, g.clip_id);
        out.push(item, g.clip_id, &g.visible_runs, whole);
    }
}

fn dedup_overlapping_labels(raw_items: Vec<PixelLabelItem>) -> Vec<PixelLabelItem> {
    let mut dedup: Vec<PixelLabelItem> = Vec::with_capacity(raw_items.len());
    for item in raw_items {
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
    dedup
}

pub(crate) fn export_labels_from_scene_opts(
    opts: LabelSceneExportOpts<'_>,
) -> Result<LabelsExportOutcome, String> {
    let LabelSceneExportOpts {
        out_json_path,
        ir,
        vp,
        rendered_dims: (rendered_width, rendered_height),
        rendered_bbox,
        font,
        shx_registry,
        allow_overwrite,
    } = opts;
    let mut measurer = LabelMeasurer {
        vp: &vp,
        shx_registry,
        font,
        fallback_fonts: None,
        glyph_metrics_cache: HashMap::with_capacity(256),
    };

    let clipper = LabelClipper::new(&vp, &ir.clips);
    let mut raw_items = wipeout::DrawnLabels::new(ir);
    let mut active_group: Option<(u32, PendingGroup)> = None;

    for prim in &ir.primitives {
        if let RichPrimitive::WipeoutMask { polygon, clip_id, .. } = prim {
            flush_pending_group(active_group.take(), &measurer, &clipper, &mut raw_items);
            raw_items.mask(polygon, *clip_id, &vp);
            continue;
        }
        let RichPrimitive::PositionedText(pt_data) = prim else {
            continue;
        };
        let crate::rich_ir::PositionedTextData {
            text,
            anchor_world,
            height_world,
            etype,
            handle,
            is_label,
            label_group,
            group_full_text,
            group_anchor_world,
            style,
            clip_id,
            ..
        } = pt_data.as_ref();
        if !*is_label {
            continue;
        }

        if active_group.as_ref().is_some_and(|(gid, g)| Some(*gid) != *label_group || g.clip_id != *clip_id) {
            flush_pending_group(active_group.take(), &measurer, &clipper, &mut raw_items);
        }

        // Same size cull as the vector emitters. The raster greeks small runs instead of
        // dropping them, so the sidecar never applies the subpixel cull (#1366).
        let px_h = crate::rich_ir::text_layout::screen_em_px(*height_world, vp.scale);
        if crate::rich_ir::text_layout::text_run_culled(etype, px_h, false) {
            continue;
        }
        let resolved = ir.styles.get(*style);
        let placement = TextPlacement::from_rich(pt_data.as_ref(), resolved.map_or(255, |s| s.alpha));
        let Some(sb) = measurer.measure_line_screen_bbox(&placement) else {
            continue;
        };

        let layer = resolved
            .map(|s| s.layer_name.clone())
            .unwrap_or_default();

        if let Some(gid) = *label_group {
            if let Some((_, ref mut g)) = active_group {
                g.box_acc.0 = g.box_acc.0.min(sb.0);
                g.box_acc.1 = g.box_acc.1.min(sb.1);
                g.box_acc.2 = g.box_acc.2.max(sb.2);
                g.box_acc.3 = g.box_acc.3.max(sb.3);
                g.height_world = g.height_world.max(*height_world);
            } else {
                active_group = Some((
                    gid,
                    PendingGroup {
                        text: group_full_text.clone().unwrap_or_else(|| text.clone()),
                        etype,
                        layer,
                        handle: handle.clone(),
                        anchor_world: group_anchor_world.unwrap_or(*anchor_world),
                        height_world: *height_world,
                        clip_id: *clip_id,
                        box_acc: sb,
                        visible_runs: Vec::new(),
                    },
                ));
            }
            // Inter-line whitespace and runs outside the viewport aren't visible ink;
            // a run clipped to a sliver is, and must be covered too.
            if raw_items.needs_coverage(*clip_id) {
                if let (Some((_, g)), Some(bbox)) =
                    (active_group.as_mut(), clipper.visible_box(sb, *clip_id))
                {
                    g.visible_runs.push(bbox);
                }
            }
        } else if let Some(item) = measurer.build_item(
            LabelCandidate {
                text: text.clone(),
                etype,
                layer,
                handle: handle.clone(),
                anchor_world: *anchor_world,
                screen_box: sb,
                height_world: *height_world,
                clip_id: *clip_id,
            },
            &clipper,
        ) {
            let whole = || clipper.visible_box(sb, *clip_id);
            raw_items.push(item, *clip_id, &[], whole);
        }
    }
    flush_pending_group(active_group.take(), &measurer, &clipper, &mut raw_items);
    let mut dedup = dedup_overlapping_labels(raw_items.visible());

    // JPEG may be resized after rendering. Measure at the source resolution,
    // then scale the boxes using the actual independently rounded dimensions.
    let resize_x = f64::from(rendered_width) / f64::from(vp.width);
    let resize_y = f64::from(rendered_height) / f64::from(vp.height);
    let scale_inv = 1.0 / vp.scale.max(1e-9);
    let as_text_items: Vec<crate::TextItem> = dedup
        .iter()
        .map(|it| crate::TextItem {
            x: it.world_xy[0],
            y: it.world_xy[1],
            cx: it.world_xy[0],
            cy: it.world_xy[1],
            text: it.text.clone(),
            etype: it.etype.clone(),
            layer: it.layer.clone(),
            aci: 7,
            rgb: None,
            height: (it.height_px * scale_inv).max(1e-3),
            handle: it.handle.clone(),
            visual_bbox: None,
        })
        .collect();
    let (_consumed, added) = crate::collect_stitched_numeric_tokens(&as_text_items);
    if !added.is_empty() {
        let mut seen_labels: std::collections::HashSet<(i64, i64, String)> = dedup
            .iter()
            .map(|d| {
                (
                    (d.world_xy[0] * 10.0).round() as i64,
                    (d.world_xy[1] * 10.0).round() as i64,
                    d.text.clone(),
                )
            })
            .collect();
        let rw = f64::from(vp.width);
        let rh = f64::from(vp.height);
        for st in added {
            let k = (
                (st.cx * 10.0).round() as i64,
                (st.cy * 10.0).round() as i64,
                st.text.clone(),
            );
            if !seen_labels.insert(k) {
                continue;
            }
            let h_px = (st.height * vp.scale).max(1.0);
            let half_w_px = 0.5 * crate::estimate_cad_text_width(&st.text, h_px, 1.0);
            let (px, py) = vp.to_svg_px(st.cx, st.cy);
            let x0 = (px - half_w_px).clamp(0.0, rw);
            let y0 = (py - 0.5 * h_px).clamp(0.0, rh);
            let x1 = (px + half_w_px).clamp(0.0, rw);
            let y1 = (py + 0.5 * h_px).clamp(0.0, rh);
            dedup.push(PixelLabelItem {
                text: st.text,
                etype: "STITCHED_TOKEN".to_string(),
                layer: st.layer,
                handle: st.handle,
                world_xy: [st.cx, st.cy],
                pixel_bbox: [x0, y0, x1, y1],
                norm_bbox: [x0 / rw, y0 / rh, x1 / rw, y1 / rh],
                height_px: h_px,
            });
        }
    }

    if vp.dims() != (rendered_width, rendered_height) {
        for item in &mut dedup {
            for (v, factor) in item.pixel_bbox.iter_mut().zip([resize_x, resize_y, resize_x, resize_y]) {
                *v = (*v * factor * 100.0).round() / 100.0;
            }
            item.height_px = (item.height_px * resize_y * 100.0).round() / 100.0;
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
    check_labels_out_writable(out_path, allow_overwrite)?;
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
// 2. Pure-Rust Vector SVG Exporter (consumes `RichSceneIR`)
// ---------------------------------------------------------------------------

/// Resolved SVG state of one [`crate::rich_ir::ClipRegion`] together with its parent chain.
///
/// Mirrors the PNG backend's `CachedClipMask` (`render.rs`): `Unclipped` and `Empty` are
/// different outcomes. An off-canvas non-inverted clip shows nothing, so it is `Empty`
/// rather than collapsing into "no clip" and drawing everything (#1715).
#[derive(Debug, Clone, PartialEq, Eq)]
enum SvgClip {
    /// No clip applies (no region, or a chain of degenerate/off-canvas inverted regions).
    Unclipped,
    /// The `<clipPath>` id that carries this region and, through `clip-path`, its parents.
    Path(String),
    /// Nothing bound to this region is visible.
    Empty,
}

/// Build the `<clipPath>` defs for every IR clip region, resolving each one the way the PNG
/// backend's `build_clip_mask_for` / `intersect_region` do:
/// - a region with fewer than 3 points is skipped and inherits its parent's state;
/// - an `Empty` parent makes every child `Empty`;
/// - a region left without area after clipping to the viewport margin, or whose clipped
///   bounding box lies wholly outside the canvas `[0,w]×[0,h]`, is `Empty` when non-inverted,
///   and inherits its parent's state when inverted (the hole is off screen), matching the
///   canvas test in `render.rs` `intersect_region` and `render_vello.rs` `sync_clip`;
/// - a region whose visible rect (its clipped bbox clamped to the canvas, or the whole canvas
///   when inverted) does not overlap its parent's is `Empty`, like PNG's `Masked` rect
///   intersection, so disjoint nested clips write no `<clipPath>`;
/// - otherwise it becomes a `<clipPath>` that references its parent's `<clipPath>`.
///
/// Parents are resolved before children; a forward or missing parent link counts as none,
/// like [`crate::rich_ir::clip_chain`].
fn resolve_svg_clips(clips: &[crate::rich_ir::ClipRegion], vp: &SvgViewport) -> (String, Vec<SvgClip>) {
    let mut defs_buf = String::new();
    // Each region's state and, for a `Path`, its visible canvas rect (PNG `Masked`'s rect).
    let mut resolved: Vec<(SvgClip, Option<CanvasRect>)> = Vec::with_capacity(clips.len());
    let (pw, ph) = (vp.width as f32, vp.height as f32);
    for (idx, reg) in clips.iter().enumerate() {
        let (parent, parent_rect) = reg
            .parent_clip
            .and_then(|pid| resolved.get(pid as usize))
            .cloned()
            .unwrap_or((SvgClip::Unclipped, None));
        if matches!(parent, SvgClip::Empty) || reg.polygon_world.len() < 3 {
            resolved.push((parent, parent_rect));
            continue;
        }
        let mut d = String::new();
        let raw_poly: Vec<(f64, f64)> = reg
            .polygon_world
            .iter()
            .map(|pt| vp.to_px_f64(pt[0], pt[1]))
            .filter(|&(x, y)| x.is_finite() && y.is_finite())
            .collect();
        let clipped = crate::render::clip_polygon_f64(&raw_poly, vp.clip_rect());
        let bbox = (clipped.len() >= 3)
            .then(|| clipped_canvas_bbox(&clipped))
            .filter(|&(bx0, by0, bx1, by1)| !(bx1 < 0.0 || bx0 > pw || by1 < 0.0 || by0 > ph));
        if bbox.is_some() {
            let _ = push_compact_svg_subpath(&mut d, &clipped, true);
        }
        let Some((bx0, by0, bx1, by1)) = bbox.filter(|_| !d.is_empty()) else {
            resolved.push(if reg.inverted { (parent, parent_rect) } else { (SvgClip::Empty, None) });
            continue;
        };
        let mut rect = if reg.inverted {
            (0.0, 0.0, pw, ph)
        } else {
            (bx0.clamp(0.0, pw), by0.clamp(0.0, ph), bx1.clamp(0.0, pw), by1.clamp(0.0, ph))
        };
        if let Some(o) = parent_rect {
            rect = (rect.0.max(o.0), rect.1.max(o.1), rect.2.min(o.2), rect.3.min(o.3));
            if rect.2 <= rect.0 || rect.3 <= rect.1 {
                resolved.push((SvgClip::Empty, None));
                continue;
            }
        }
        let cid = format!("ir_clip_{idx}");
        let parent_attr = match &parent {
            SvgClip::Path(p) => format!(" clip-path=\"url(#{p})\""),
            _ => String::new(),
        };
        if reg.inverted {
            let outer = format!(
                "M0 0 H{} V{} H0 Z ",
                fmt_coord(vp.width as f64),
                fmt_coord(vp.height as f64)
            );
            let _ = writeln!(
                defs_buf,
                "  <clipPath id=\"{cid}\"{parent_attr} clip-rule=\"evenodd\"><path clip-rule=\"evenodd\" fill-rule=\"evenodd\" d=\"{outer}{d}\"/></clipPath>"
            );
        } else {
            let _ = writeln!(
                defs_buf,
                "  <clipPath id=\"{cid}\"{parent_attr}><path d=\"{d}\"/></clipPath>"
            );
        }
        resolved.push((SvgClip::Path(cid), Some(rect)));
    }
    (defs_buf, resolved.into_iter().map(|(clip, _)| clip).collect())
}

/// Canvas-pixel rect `(x0, y0, x1, y1)`, in `f32` like the PNG backend's clip rects.
type CanvasRect = (f32, f32, f32, f32);

/// Bounding box of a margin-clipped clip polygon (canvas pixels), computed in `f32` exactly
/// like `render.rs` `intersect_region`, so the canvas test and edge cases (a box that only
/// touches an edge still counts) agree with PNG/vello (#1715).
fn clipped_canvas_bbox(clipped: &[(f64, f64)]) -> CanvasRect {
    let (mut bx0, mut by0, mut bx1, mut by1) =
        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &(x, y) in clipped {
        let (x, y) = (x as f32, y as f32);
        bx0 = bx0.min(x);
        by0 = by0.min(y);
        bx1 = bx1.max(x);
        by1 = by1.max(y);
    }
    (bx0, by0, bx1, by1)
}

struct SvgEmitter<'a> {
    ir: &'a RichSceneIR,
    vp: &'a SvgViewport,
    font: Option<&'a Font>,
    lut: &'a PaletteLut,
    base_stroke_w: f32,
    subpixel_cull: bool,
    mega_guard: bool,
    defs_buf: String,
    clip_seq: usize,
    grad_seq: usize,
    clip_ids: Vec<SvgClip>,
    layers: Vec<(String, String)>,
    open_stroke: Option<(String, String)>,
    elements_written: usize,
    text_elements: usize,
    text_clip: LabelClipper<'a>,
}

impl<'a> SvgEmitter<'a> {
    fn new(
        ir: &'a RichSceneIR,
        vp: &'a SvgViewport,
        lut: &'a PaletteLut,
        font: Option<&'a Font>,
        subpixel_cull: bool,
        mega_guard: bool,
    ) -> Self {
        let (defs_buf, clip_ids) = resolve_svg_clips(&ir.clips, vp);

        Self {
            ir,
            vp,
            lut,
            font,
            base_stroke_w: 0.95,
            subpixel_cull,
            mega_guard,
            defs_buf,
            clip_seq: 0,
            grad_seq: 0,
            clip_ids,
            layers: Vec::new(),
            open_stroke: None,
            elements_written: 0,
            text_elements: 0,
            text_clip: LabelClipper::new(vp, &ir.clips),
        }
    }

    fn begin_layer(&mut self, layer: &str) {
        let key = if layer.is_empty() { "0" } else { layer };
        if self.layers.last().is_none_or(|(name, _)| name != key) {
            self.flush_open_stroke();
            self.layers.push((key.to_owned(), String::new()));
        }
    }

    fn flush_open_stroke(&mut self) {
        if let Some((attrs, d)) = self.open_stroke.take() {
            if let Some((_, buf)) = self.layers.last_mut() {
                let _ = writeln!(buf, "  <path d=\"{d}\"{attrs}/>");
            }
        }
    }

    fn push_stroked_subpath(&mut self, layer: &str, attrs: String, d: &str) {
        if d.is_empty() { return; }
        self.begin_layer(layer);
        if let Some((style, buf)) = self.open_stroke.as_mut() {
            if *style == attrs && buf.len() < 32_768 {
                buf.push_str(d);
                return;
            }
        }
        self.flush_open_stroke();
        self.open_stroke = Some((attrs, d.to_owned()));
    }

    fn layer_buf_mut(&mut self, layer: &str) -> &mut String {
        self.begin_layer(layer);
        self.flush_open_stroke();
        if self.layers.is_empty() {
            let key = if layer.is_empty() { "0" } else { layer };
            self.layers.push((key.to_owned(), String::new()));
        }
        let last_idx = self.layers.len() - 1;
        &mut self.layers[last_idx].1
    }

    fn fmt_dash_attr(dash: Option<&[f32]>) -> String {
        match dash {
            Some(arr) if arr.len() >= 2 => {
                let mut s = String::from(" stroke-dasharray=\"");
                for (i, &v) in arr.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    let _ = write!(s, "{v:.1}");
                }
                s.push('"');
                s
            }
            _ => String::new(),
        }
    }

    fn resolve_dash(&self, style: &StyleEntry, force_solid: bool, explicit_dash_px: Option<[f32; 2]>) -> Option<Vec<f32>> {
        if let Some([a, b]) = explicit_dash_px {
            return Some(vec![a, b]);
        }
        if force_solid {
            return None;
        }
        resolve_linetype_dash_vector(&LinetypeScaleCtx {
            linetypes: &self.ir.linetypes,
            lt_lower: style.linetype_name.as_str(),
            world_lt_scale: style.world_lt_scale(),
            pt_per_world_unit: self.vp.scale,
            stroke_width_pt: 1.0,
            path_len_pt: 0.0,
            paper_space_linetype_scaling: self.ir.paper_space_linetype_scaling,
            measurement_metric: self.ir.measurement_metric,
            fallback_scale: 1.0,
        })
    }

    fn clip_attr(&self, clip_id: Option<u32>, override_clip: Option<&str>) -> String {
        if let Some(cid) = override_clip {
            return format!(" clip-path=\"url(#{cid})\"");
        }
        match clip_id.and_then(|id| self.clip_ids.get(id as usize)) {
            Some(SvgClip::Path(cid)) => format!(" clip-path=\"url(#{cid})\""),
            _ => String::new(),
        }
    }

    /// Whether `clip_id` resolves to an empty visible area, so nothing bound to it may
    /// be drawn. Writing it unclipped would fail open (#1715).
    fn clip_is_empty(&self, clip_id: Option<u32>) -> bool {
        matches!(
            clip_id.and_then(|id| self.clip_ids.get(id as usize)),
            Some(SvgClip::Empty)
        )
    }

    fn emit_polyline(
        &mut self,
        layer: &str,
        pts: &[[f64; 2]],
        closed: bool,
        style: &StrokeStyle<'_>,
        clip_id: Option<u32>,
    ) {
        let StrokeStyle {
            rgb,
            alpha: alpha_u8,
            width: lw_mul,
            dash,
            force_butt_cap,
        } = *style;
        if pts.len() < 2 {
            return;
        }
        let clip_rect = self.vp.clip_rect();
        let raw_pts: Vec<(f64, f64)> = pts
            .iter()
            .map(|p| self.vp.to_px_f64(p[0], p[1]))
            .filter(|&(x, y)| x.is_finite() && y.is_finite())
            .collect();
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        let mut any_emitted = false;
        let mut run_d = String::new();
        let mut px_pts: Vec<(f64, f64)> = Vec::new();
        crate::render::for_each_clipped_run(&raw_pts, closed, clip_rect, |run, keep_closed| {
            px_pts.clear();
            px_pts.reserve(run.len());
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let dedup_dist = if self.mega_guard { 0.25 } else { 0.05 };
            for &(px, py) in run {
                min_x = min_x.min(px);
                min_y = min_y.min(py);
                max_x = max_x.max(px);
                max_y = max_y.max(py);
                if let Some(&(lx, ly)) = px_pts.last() {
                    if (px - lx).hypot(py - ly) < dedup_dist {
                        continue;
                    }
                }
                px_pts.push((px, py));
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
            if max_x < -32.0 || min_x > wf + 32.0 || max_y < -32.0 || min_y > hf + 32.0 {
                return;
            }
            if push_compact_svg_subpath(&mut run_d, &px_pts, keep_closed) {
                any_emitted = true;
            }
        });
        if any_emitted {
            let hex = fmt_hex(rgb);
            let sw = (self.base_stroke_w * lw_mul).max(0.45);
            let dash_attr = Self::fmt_dash_attr(dash);
            let op_attr = if alpha_u8 < 255 {
                format!(" stroke-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
            } else {
                String::new()
            };
            let clip_attr = self.clip_attr(clip_id, None);
            let cap_attr = if force_butt_cap {
                " stroke-linecap=\"butt\" stroke-linejoin=\"miter\""
            } else {
                ""
            };
            let style_attrs = format!(
                " stroke=\"{hex}\" stroke-width=\"{}\"{dash_attr}{op_attr}{cap_attr}{clip_attr}",
                fmt_coord(sw as f64)
            );
            self.push_stroked_subpath(layer, style_attrs, &run_d);
            self.elements_written += 1;
        }
    }

    fn emit_segments(
        &mut self,
        layer: &str,
        segments: &[([f64; 2], [f64; 2])],
        hatch_clip: Option<&(Vec<Vec<[f64; 2]>>, RichFillRule)>,
        style: &StrokeStyle<'_>,
        clip_id: Option<u32>,
    ) {
        let StrokeStyle {
            rgb,
            alpha: alpha_u8,
            width: lw_mul,
            dash,
            force_butt_cap: _,
        } = *style;
        if segments.is_empty() {
            return;
        }
        let clip_rect = self.vp.clip_rect();
        let mut override_clip_id: Option<String> = None;
        if let Some((loops, rule)) = hatch_clip {
            let mut bd = String::new();
            for ring in loops {
                if ring.len() < 3 {
                    continue;
                }
                let raw: Vec<(f64, f64)> = ring
                    .iter()
                    .take(65536)
                    .map(|p| self.vp.to_px_f64(p[0], p[1]))
                    .collect();
                let clipped = crate::render::clip_polygon_f64(&raw, clip_rect);
                if clipped.len() < 3 {
                    continue;
                }
                let _ = write!(bd, "M{} {}", fmt_coord(clipped[0].0), fmt_coord(clipped[0].1));
                for &(px, py) in &clipped[1..] {
                    let _ = write!(bd, " L{} {}", fmt_coord(px), fmt_coord(py));
                }
                bd.push_str("Z ");
            }
            if !bd.is_empty() {
                self.clip_seq += 1;
                let cid = format!("hc_{}", self.clip_seq);
                let rule_attr = if *rule == RichFillRule::EvenOdd {
                    " clip-rule=\"evenodd\""
                } else {
                    ""
                };
                let parent_attr = self.clip_attr(clip_id, None);
                let _ = writeln!(
                    self.defs_buf,
                    "  <clipPath id=\"{cid}\"{parent_attr}><path d=\"{}\"{rule_attr}/></clipPath>",
                    bd.trim_end()
                );
                override_clip_id = Some(cid);
            }
        }

        let mut d = String::with_capacity(segments.len().min(4096) * 18);
        let mut count = 0usize;
        let min_seg_len = if self.mega_guard { 0.25 } else { 0.05 };
        for &(a, b) in segments {
            let p0 = self.vp.to_px_f64(a[0], a[1]);
            let p1 = self.vp.to_px_f64(b[0], b[1]);
            let Some(((s0x, s0y), (s1x, s1y))) = crate::render::clip_segment_f64(p0, p1, clip_rect) else {
                continue;
            };
            if (s1x - s0x).hypot(s1y - s0y) < min_seg_len {
                continue;
            }
            if push_compact_svg_subpath(&mut d, &[(s0x, s0y), (s1x, s1y)], false) {
                count += 1;
            }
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
        let clip_attr = self.clip_attr(clip_id, override_clip_id.as_deref());
        let style_attrs = format!(
            " stroke=\"{hex}\" stroke-width=\"{}\"{dash_attr}{op_attr}{clip_attr}",
            fmt_coord(sw as f64)
        );
        self.push_stroked_subpath(layer, style_attrs, &d);
        self.elements_written += 1;
    }

    fn emit_svg_gradient_def(
        &mut self,
        g: &crate::rich_ir::GradientFillMeta,
        bounds: [f64; 4],
        alpha_u8: u8,
    ) -> Option<String> {
        let [gx0, gy0, gx1, gy1] = bounds;
        if !(gx0 < gx1 && gy0 < gy1) {
            return None;
        }
        let gid = format!("ir_grad_{}", self.grad_seq);
        self.grad_seq += 1;
        let cx = (gx0 + gx1) * 0.5;
        let cy = (gy0 + gy1) * 0.5;
        let half = (((gx1 - gx0) * 0.5).hypot((gy1 - gy0) * 0.5)).max(1.0);
        let tag = if g.kind.is_radial() {
            let _ = writeln!(
                self.defs_buf,
                "  <radialGradient id=\"{gid}\" gradientUnits=\"userSpaceOnUse\" cx=\"{}\" cy=\"{}\" r=\"{}\">",
                fmt_coord(cx),
                fmt_coord(cy),
                fmt_coord(half),
            );
            "radialGradient"
        } else {
            let ang_px = -(g.angle_rad + self.vp.extra_rot_rad());
            let dx = ang_px.cos() * half;
            let dy = ang_px.sin() * half;
            let _ = writeln!(
                self.defs_buf,
                "  <linearGradient id=\"{gid}\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">",
                fmt_coord(cx - dx),
                fmt_coord(cy - dy),
                fmt_coord(cx + dx),
                fmt_coord(cy + dy),
            );
            "linearGradient"
        };
        let stop_op = if alpha_u8 < 255 {
            format!(" stop-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
        } else {
            String::new()
        };
        for (pos, col) in g.effective_stops() {
            let c = self.lut.resolve_fill_resolved(col);
            let _ = writeln!(
                self.defs_buf,
                "    <stop offset=\"{:.1}%\" stop-color=\"{}\"{stop_op}/>",
                pos * 100.0,
                fmt_hex(c),
            );
        }
        let _ = writeln!(self.defs_buf, "  </{tag}>");
        Some(gid)
    }

    fn emit_filled_contours(
        &mut self,
        layer: &str,
        contours: &[Vec<[f64; 2]>],
        fill: SvgFillStyle<'_>,
        clip_id: Option<u32>,
    ) {
        let SvgFillStyle {
            rgb,
            alpha_u8,
            fill_rule,
            gradient,
        } = fill;
        let mut d = String::new();
        let mut any = false;
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        let mut g_min_x = f64::INFINITY;
        let mut g_min_y = f64::INFINITY;
        let mut g_max_x = f64::NEG_INFINITY;
        let mut g_max_y = f64::NEG_INFINITY;

        let clip_rect = self.vp.clip_rect();
        for ring in contours {
            if ring.len() < 3 {
                continue;
            }
            let raw: Vec<(f64, f64)> = ring
                .iter()
                .take(65536)
                .map(|p| self.vp.to_px_f64(p[0], p[1]))
                .collect();
            let clipped = crate::render::clip_polygon_f64(&raw, clip_rect);
            if clipped.len() < 3 {
                continue;
            }
            let mut kept: Vec<(f64, f64)> = Vec::with_capacity(clipped.len());
            let dedup_dist = if self.mega_guard { 0.25 } else { 0.05 };
            for &(px, py) in clipped.iter() {
                g_min_x = g_min_x.min(px);
                g_min_y = g_min_y.min(py);
                g_max_x = g_max_x.max(px);
                g_max_y = g_max_y.max(py);
                if let Some(&(lx, ly)) = kept.last() {
                    if (px - lx).hypot(py - ly) < dedup_dist {
                        continue;
                    }
                }
                kept.push((px, py));
            }
            if kept.len() >= 3 && push_compact_svg_subpath(&mut d, &kept, true) {
                any = true;
            }
        }
        if !any {
            return;
        }
        if g_max_x < -32.0 || g_min_x > wf + 32.0 || g_max_y < -32.0 || g_min_y > hf + 32.0 {
            return;
        }
        let rule = if fill_rule == RichFillRule::EvenOdd {
            " fill-rule=\"evenodd\""
        } else {
            ""
        };
        let grad_id = gradient.and_then(|g| {
            self.emit_svg_gradient_def(g, [g_min_x, g_min_y, g_max_x, g_max_y], alpha_u8)
        });
        let (fill_attr, op_attr) = if let Some(gid) = grad_id {
            (format!("url(#{gid})"), String::new())
        } else {
            let op = if alpha_u8 < 255 {
                format!(" fill-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
            } else {
                String::new()
            };
            (fmt_hex(rgb), op)
        };
        let clip_attr = self.clip_attr(clip_id, None);
        let elem = format!(
            "  <path d=\"{}\" fill=\"{fill_attr}\" stroke=\"none\"{rule}{op_attr}{clip_attr}/>\n",
            d.trim_end()
        );
        self.layer_buf_mut(layer).push_str(&elem);
        self.elements_written += 1;
    }

    fn emit_text(
        &mut self,
        layer: &str,
        etype: &str,
        placement: &TextPlacement<'_>,
        rgb: (u8, u8, u8),
        clip_id: Option<u32>,
    ) {
        let TextPlacement {
            text,
            anchor_world,
            height_world,
            width_factor,
            rot_rad,
            align_x,
            align_y,
            underlined,
            ..
        } = *placement;
        if text.is_empty() {
            return;
        }
        let px_h = crate::rich_ir::text_layout::screen_em_px(height_world, self.vp.scale);
        if crate::rich_ir::text_layout::text_run_culled(etype, px_h, self.mega_guard || self.subpixel_cull) {
            return;
        }
        let (bx, by) = self.vp.to_svg_px(anchor_world[0], anchor_world[1]);
        if !bx.is_finite() || !by.is_finite() {
            return;
        }
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        let eff_rot_deg = self.vp.screen_text_rot_rad(rot_rad).to_degrees();
        let anchor = if align_x >= 0.75 {
            "end"
        } else if align_x >= 0.25 {
            "middle"
        } else {
            "start"
        };
        let baseline_dy = px_h * 0.85 * (align_y as f64);
        let hex = fmt_hex(rgb);
        let tf_attr = if eff_rot_deg.abs() > 0.5 {
            format!(
                " transform=\"rotate({:.2} {} {})\"",
                eff_rot_deg,
                fmt_coord(bx),
                fmt_coord(by)
            )
        } else {
            String::new()
        };
        let dec_attr = if underlined {
            " text-decoration=\"underline\""
        } else {
            ""
        };
        let expanded_text: String = crate::render::expand_single_line_tabs(text, 512)
            .into_iter()
            .collect();
        if expanded_text.is_empty() {
            return;
        }
        // A viewer drops spaces at both ends and all but one in between; `textLength` counts them.
        let space_attr = if expanded_text.starts_with(' ')
            || expanded_text.ends_with(' ')
            || expanded_text.contains("  ")
        {
            " xml:space=\"preserve\""
        } else {
            ""
        };
        let clip_attr = self.clip_attr(clip_id, None);
        let advance = crate::rich_ir::text_layout::line_advance_em(self.font, &expanded_text)
            * px_h * f64::from(crate::rich_ir::text_layout::horizontal_scale(width_factor));
        let Some(page) = tiny_skia::Rect::from_xywh(0., 0., wf as f32, hf as f32) else {
            return;
        };
        // A clip-path only hides text; viewers would still search and extract it (#1426).
        if !crate::rich_ir::text_layout::run_bounds(
            (bx as f32, by as f32), advance as f32, px_h as f32, (align_x, align_y),
            if eff_rot_deg.abs() > 0.5 { eff_rot_deg as f32 } else { 0. }, 2. * px_h as f32,
        ).and_then(|r| r.intersect(&page)).is_some_and(|r| self.text_clip.keeps_run(r, clip_id)) {
            return;
        }
        let length = if advance > 0.0 && advance.is_finite() {
            format!(" textLength=\"{}\" lengthAdjust=\"spacingAndGlyphs\"", fmt_coord(advance))
        } else {
            String::new()
        };
        let opacity = if placement.alpha == 255 {
            String::new()
        } else {
            format!(" fill-opacity=\"{:.3}\"", f32::from(placement.alpha) / 255.0)
        };
        let elem = format!(
            "  <text x=\"{}\" y=\"{}\" font-size=\"{:.6}\" fill=\"{hex}\"{opacity} stroke=\"none\" text-anchor=\"{anchor}\" font-family=\"Noto Sans CJK SC, sans-serif\"{length}{space_attr}{tf_attr}{dec_attr}{clip_attr}>{}</text>\n",
            fmt_coord(bx),
            fmt_coord(by + baseline_dy),
            px_h,
            escape_xml(&expanded_text),
        );
        self.layer_buf_mut(layer).push_str(&elem);
        self.elements_written += 1;
        self.text_elements += 1;
    }

    fn emit_all(&mut self) {
        let bg_rgb = if self.lut.theme == ThemeMode::Dark {
            (0, 0, 0)
        } else {
            (255, 255, 255)
        };
        for prim in &self.ir.primitives {
            if self.clip_is_empty(prim.clip_id()) {
                continue;
            }
            let Some(style) = self.ir.styles.get(prim.style_id()) else {
                continue;
            };
            let layer = style.layer_name.as_str();
            let base_lw = self.lut.effective_lw_mul(style);

            match prim {
                RichPrimitive::StrokePolyline {
                    pts,
                    closed,
                    width_mul,
                    constant_width_world,
                    force_solid,
                    explicit_dash_px,
                    clip_id,
                    ..
                } => {
                    let rgb = self.lut.resolve_resolved(style.color);
                    let is_wide = *constant_width_world > 1e-6;
                    let max_mul = (self.vp.width.max(self.vp.height) as f32
                        / self.base_stroke_w.max(0.2))
                    .max(6.0);
                    let eff_lw = if is_wide {
                        let cw_px = (*constant_width_world * self.vp.scale) as f32;
                        clamp_wide_stroke_mul(cw_px / self.base_stroke_w.max(0.2), base_lw * *width_mul, max_mul)
                    } else {
                        base_lw * *width_mul
                    };
                    let dash = self.resolve_dash(style, *force_solid, *explicit_dash_px);
                    self.emit_polyline(
                        layer,
                        pts,
                        *closed,
                        &StrokeStyle {
                            rgb,
                            alpha: style.alpha,
                            width: eff_lw,
                            dash: dash.as_deref(),
                            force_butt_cap: is_wide,
                        },
                        *clip_id,
                    );
                }
                RichPrimitive::Circle {
                    center,
                    radius,
                    width_mul,
                    force_solid,
                    clip_id,
                    ..
                } => {
                    let r = radius.abs();
                    let r_px = r * self.vp.scale;
                    if (self.subpixel_cull || self.mega_guard) && r_px < 0.25 {
                        continue;
                    }
                    // Use unclamped f64 coordinates (#5.10) so giant-radius circles viewed in a
                    // local `--bbox` crop never suffer ±100,000 px center clamping distortion.
                    let (cx, cy) = self.vp.to_px_f64(center[0], center[1]);
                    if !cx.is_finite() || !cy.is_finite() || !r_px.is_finite() || r <= 0.0 {
                        continue;
                    }
                    let wf = self.vp.width as f64;
                    let hf = self.vp.height as f64;
                    if cx + r_px < -32.0 || cx - r_px > wf + 32.0 || cy + r_px < -32.0 || cy - r_px > hf + 32.0 {
                        continue;
                    }
                    let rgb = self.lut.resolve_resolved(style.color);
                    let dash = self.resolve_dash(style, *force_solid, None);
                    let fully_in_view = cx - r_px >= -32.0
                        && cx + r_px <= wf + 32.0
                        && cy - r_px >= -32.0
                        && cy + r_px <= hf + 32.0
                        && cx.abs() < 50_000.0
                        && cy.abs() < 50_000.0
                        && r_px < 50_000.0;
                    if fully_in_view {
                        let hex = fmt_hex(rgb);
                        let sw = (self.base_stroke_w * base_lw * *width_mul).max(0.45);
                        let dash_attr = Self::fmt_dash_attr(dash.as_deref());
                        let op_attr = if style.alpha < 255 {
                            format!(" stroke-opacity=\"{:.2}\"", (style.alpha as f32) / 255.0)
                        } else {
                            String::new()
                        };
                        let clip_attr = self.clip_attr(*clip_id, None);
                        let elem = format!(
                            "  <circle cx=\"{}\" cy=\"{}\" r=\"{}\" stroke=\"{hex}\" stroke-width=\"{sw:.2}\"{dash_attr}{op_attr}{clip_attr}/>\n",
                            fmt_coord(cx),
                            fmt_coord(cy),
                            fmt_coord(r_px),
                        );
                        self.layer_buf_mut(layer).push_str(&elem);
                        self.elements_written += 1;
                    } else {
                        // Circle extends outside viewport (or has huge radius): tessellate only
                        // the angular span intersecting the viewport and emit via clipped polyline.
                        let vp_cx = 0.5 * wf;
                        let vp_cy = 0.5 * hf;
                        let vp_half_diag = 0.5 * wf.hypot(hf) + 64.0;
                        let dx = vp_cx - cx;
                        let dy = vp_cy - cy;
                        let dist = dx.hypot(dy);
                        if dist > r_px + vp_half_diag || (r_px > vp_half_diag && dist < r_px - vp_half_diag) {
                            continue;
                        }
                        let (a_start, a_span, closed_ring) = if dist > vp_half_diag * 1.25 {
                            // Map viewport center back to world direction (note Y flip in SVG px and -ucs_deg rotation)
                            let a_mid = (-dy).atan2(dx) + self.ir.ucs_deg.to_radians();
                            let half_ang = (vp_half_diag / dist.max(1.0)).asin().min(std::f64::consts::PI) + 0.02;
                            if half_ang * 2.0 >= std::f64::consts::TAU - 0.05 {
                                (0.0, std::f64::consts::TAU, true)
                            } else {
                                (a_mid - half_ang, half_ang * 2.0, false)
                            }
                        } else {
                            (0.0, std::f64::consts::TAU, true)
                        };
                        let steps = ((r_px * a_span / 3.0).ceil() as usize).clamp(24, 256);
                        let mut pts = Vec::with_capacity(steps + 1);
                        let end_i = if closed_ring { steps } else { steps + 1 };
                        for i in 0..end_i {
                            let a = a_start + a_span * (i as f64) / (steps as f64);
                            pts.push([center[0] + r * a.cos(), center[1] + r * a.sin()]);
                        }
                        self.emit_polyline(
                            layer,
                            &pts,
                            closed_ring,
                            &StrokeStyle {
                                rgb,
                                alpha: style.alpha,
                                width: base_lw * *width_mul,
                                dash: dash.as_deref(),
                                force_butt_cap: false,
                            },
                            *clip_id,
                        );
                    }
                }
                RichPrimitive::StrokeSegments(seg_data) => {
                    let crate::rich_ir::StrokeSegmentsData {
                        segments,
                        width_mul,
                        force_solid,
                        hatch_clip_loops,
                        clip_id,
                        ..
                    } = seg_data.as_ref();
                    let rgb = self.lut.resolve_resolved(style.color);
                    let dash = self.resolve_dash(style, *force_solid, None);
                    self.emit_segments(
                        layer,
                        segments,
                        hatch_clip_loops.as_ref(),
                        &StrokeStyle {
                            rgb,
                            alpha: style.alpha,
                            width: base_lw * *width_mul,
                            dash: dash.as_deref(),
                            force_butt_cap: false,
                        },
                        *clip_id,
                    );
                }
                RichPrimitive::FilledContours {
                    contours, fill_rule, use_fill_palette, alpha_override, gradient, clip_id, ..
                } => {
                    let rgb = if *use_fill_palette {
                        self.lut.resolve_fill_resolved(style.color)
                    } else {
                        self.lut.resolve_resolved(style.color)
                    };
                    let fill = SvgFillStyle {
                        rgb,
                        alpha_u8: alpha_override.unwrap_or(style.alpha),
                        fill_rule: *fill_rule,
                        gradient: gradient.as_deref(),
                    };
                    self.emit_filled_contours(layer, contours, fill, *clip_id);
                }
                RichPrimitive::WipeoutMask { polygon, clip_id, .. } => {
                    let fill = SvgFillStyle {
                        rgb: bg_rgb, alpha_u8: 255, fill_rule: RichFillRule::EvenOdd, gradient: None,
                    };
                    self.emit_filled_contours(layer, std::slice::from_ref(polygon), fill, *clip_id);
                }
                RichPrimitive::PointMarker { pos, clip_id, .. } => {
                    let rgb = self.lut.resolve_resolved(style.color);
                    let d = 1.6 / self.vp.scale.max(1e-9);
                    let pt_style = StrokeStyle {
                        rgb,
                        alpha: style.alpha,
                        width: 0.75,
                        dash: None,
                        force_butt_cap: false,
                    };
                    self.emit_polyline(
                        layer,
                        &[[pos[0] - d, pos[1]], [pos[0] + d, pos[1]]],
                        false,
                        &pt_style,
                        *clip_id,
                    );
                    self.emit_polyline(
                        layer,
                        &[[pos[0], pos[1] - d], [pos[0], pos[1] + d]],
                        false,
                        &pt_style,
                        *clip_id,
                    );
                }
                RichPrimitive::PositionedText(pt_data) => {
                    let rgb = self.lut.resolve_resolved(style.color);
                    let placement = TextPlacement::from_rich(pt_data.as_ref(), style.alpha);
                    self.emit_text(layer, pt_data.etype, &placement, rgb, pt_data.clip_id);
                }
                RichPrimitive::RasterQuad(rq) => {
                    self.emit_raster_quad(layer, &rq.spec, &rq.decoded, rq.clip_id);
                }
            }
        }
    }

    fn emit_raster_quad(
        &mut self,
        layer: &str,
        spec: &crate::rich_ir::raster_vpclip::RasterQuadSpec,
        decoded: &crate::rich_ir::raster_vpclip::DecodedRasterImage,
        clip_id: Option<u32>,
    ) {
        use base64::Engine;
        let img_w = decoded.width.max(1) as f64;
        let img_h = decoded.height.max(1) as f64;
        let sx = spec.pixel_size[0].max(1) as f64 / img_w;
        let sy = spec.pixel_size[1].max(1) as f64 / img_h;
        let (u_wx, u_wy) = (spec.u_vec[0] * sx, spec.u_vec[1] * sx);
        let (v_wx, v_wy) = (spec.v_vec[0] * sy, spec.v_vec[1] * sy);
        let (tl_wx, tl_wy) = (spec.origin[0] + v_wx * img_h, spec.origin[1] + v_wy * img_h);
        let (tl_px, tl_py) = self.vp.to_px_f64(tl_wx, tl_wy);
        let (tr_px, tr_py) = self.vp.to_px_f64(tl_wx + u_wx * img_w, tl_wy + u_wy * img_w);
        let (bl_px, bl_py) = self.vp.to_px_f64(spec.origin[0], spec.origin[1]);
        let (a, ky) = ((tr_px - tl_px) / img_w, (tr_py - tl_py) / img_w);
        let (kx, d) = ((bl_px - tl_px) / img_h, (bl_py - tl_py) / img_h);
        if ![tl_px, tl_py, a, ky, kx, d].iter().all(|v| v.is_finite()) {
            return;
        }
        // #1728: honour the IMAGECLIP boundary like render.rs (mask, inverted) and pdf_export.rs.
        // A keep-inside clip that leaves nothing on the canvas draws nothing; an empty
        // inverted clip keeps the whole image.
        let mut image_clip_d = String::new();
        if let Some(poly) = spec.clip_polygon.as_deref().filter(|p| p.len() >= 3) {
            let raw: Vec<(f64, f64)> = poly
                .iter()
                .map(|p| self.vp.to_px_f64(p[0], p[1]))
                .filter(|&(x, y)| x.is_finite() && y.is_finite())
                .collect();
            let clipped = crate::render::clip_polygon_f64(&raw, self.vp.clip_rect());
            if clipped.len() >= 3 {
                let _ = push_compact_svg_subpath(&mut image_clip_d, &clipped, true);
            }
            if image_clip_d.is_empty() && !spec.clip_inverted {
                return;
            }
        }
        let (mime, encoded) = if let Some(ref raw) = decoded.raw_jpeg {
            ("image/jpeg", base64::engine::general_purpose::STANDARD.encode(raw.as_slice()))
        } else {
            let mut straight = Vec::with_capacity(decoded.rgba_premul.len());
            for px in decoded.rgba_premul.chunks_exact(4) {
                let pa = px[3] as u32;
                if pa == 0 {
                    straight.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    straight.push(((px[0] as u32 * 255 + pa / 2) / pa).min(255) as u8);
                    straight.push(((px[1] as u32 * 255 + pa / 2) / pa).min(255) as u8);
                    straight.push(((px[2] as u32 * 255 + pa / 2) / pa).min(255) as u8);
                    straight.push(pa as u8);
                }
            }
            let mut png = Vec::new();
            let enc = image::codecs::png::PngEncoder::new(&mut png);
            if image::ImageEncoder::write_image(
                enc, &straight, decoded.width, decoded.height, image::ExtendedColorType::Rgba8,
            )
            .is_err()
            {
                return;
            }
            ("image/png", base64::engine::general_purpose::STANDARD.encode(&png))
        };
        let op_attr = if spec.alpha < 255 {
            format!(" opacity=\"{:.2}\"", (spec.alpha as f32) / 255.0)
        } else {
            String::new()
        };
        let parent_attr = self.clip_attr(clip_id, None);
        let mut image_clip_attr = String::new();
        if !image_clip_d.is_empty() {
            self.clip_seq += 1;
            let cid = format!("ic_{}", self.clip_seq);
            // Never nest `clip-path` on `<clipPath>` itself (Inkscape 1.4.3 ignores it); apply
            // parent XCLIP/VPCLIP and IMAGECLIP as nested wrapper `<g>` elements instead.
            if spec.clip_inverted {
                let outer = format!(
                    "M0 0 H{} V{} H0 Z ",
                    fmt_coord(self.vp.width as f64),
                    fmt_coord(self.vp.height as f64)
                );
                let _ = writeln!(
                    self.defs_buf,
                    "  <clipPath id=\"{cid}\" clip-rule=\"evenodd\"><path clip-rule=\"evenodd\" fill-rule=\"evenodd\" d=\"{outer}{image_clip_d}\"/></clipPath>"
                );
            } else {
                let _ = writeln!(
                    self.defs_buf,
                    "  <clipPath id=\"{cid}\"><path d=\"{image_clip_d}\"/></clipPath>"
                );
            }
            image_clip_attr = format!(" clip-path=\"url(#{cid})\"");
        }
        // Apply `clip-path` on wrapper `<g>` elements so `userSpaceOnUse` clip paths (in canvas
        // pixels) are not transformed by `<image>`'s `transform="matrix(...)"` (SVG 2 §15.3).
        let mut body = format!(
            "<image width=\"{}\" height=\"{}\" transform=\"matrix({a:.6} {ky:.6} {kx:.6} {d:.6} {tl_px:.2} {tl_py:.2})\" href=\"data:{mime};base64,{encoded}\"{op_attr}/>",
            decoded.width, decoded.height
        );
        if !image_clip_attr.is_empty() {
            body = format!("<g{image_clip_attr}>{body}</g>");
        }
        if !parent_attr.is_empty() {
            body = format!("<g{parent_attr}>{body}</g>");
        }
        let elem = format!("  {body}\n");
        self.layer_buf_mut(layer).push_str(&elem);
        self.elements_written += 1;
    }
}

fn write_svg_chunk<W: std::io::Write>(
    w: &mut W,
    total_bytes: &mut usize,
    s: &str,
) -> std::io::Result<()> {
    w.write_all(s.as_bytes())?;
    *total_bytes += s.len();
    Ok(())
}

fn stream_svg_document<W: std::io::Write>(
    w: &mut W,
    emitter: &SvgEmitter<'_>,
    vp: SvgViewport,
    bg_hex: &str,
) -> std::io::Result<usize> {
    let mut total_bytes = 0usize;
    write_svg_chunk(w, &mut total_bytes, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n")?;
    let header = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {} {}\" width=\"{}\" height=\"{}\">\n",
        vp.width, vp.height, vp.width, vp.height
    );
    write_svg_chunk(w, &mut total_bytes, &header)?;
    if !emitter.defs_buf.is_empty() {
        write_svg_chunk(w, &mut total_bytes, "<defs>\n")?;
        write_svg_chunk(w, &mut total_bytes, &emitter.defs_buf)?;
        write_svg_chunk(w, &mut total_bytes, "</defs>\n")?;
    }
    let bg_rect = format!(
        "<rect width=\"{}\" height=\"{}\" fill=\"{bg_hex}\"/>\n",
        vp.width, vp.height
    );
    write_svg_chunk(w, &mut total_bytes, &bg_rect)?;
    for (layer_name, body) in &emitter.layers {
        if body.is_empty() {
            continue;
        }
        let open_g = format!(
            "<g data-layer=\"{}\" fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n",
            escape_xml(layer_name)
        );
        write_svg_chunk(w, &mut total_bytes, &open_g)?;
        write_svg_chunk(w, &mut total_bytes, body)?;
        write_svg_chunk(w, &mut total_bytes, "</g>\n")?;
    }
    write_svg_chunk(w, &mut total_bytes, "</svg>\n")?;
    Ok(total_bytes)
}

fn write_svg_atomic_file(
    out_path: &Path,
    emitter: &SvgEmitter<'_>,
    vp: SvgViewport,
    bg_hex: &str,
) -> Result<usize, crate::CadError> {
    use std::io::{BufWriter, Write as IoWrite};
    ensure_parent_dir(out_path)?;
    // Stream layer buffers via a same-directory temp file + atomic rename so mid-write
    // ENOSPC/I/O failures never leave a truncated `.svg` at `out_path`.
    let parent_dir = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_file = tempfile::NamedTempFile::new_in(parent_dir).map_err(|e| {
        crate::CadError::runtime(format!(
            "Failed to create temp SVG in {}: {e}",
            parent_dir.display()
        ))
    })?;
    let total_bytes = {
        let mut w = BufWriter::with_capacity(64 * 1024, tmp_file.as_file());
        let bytes = stream_svg_document(&mut w, emitter, vp, bg_hex).map_err(|e| {
            crate::CadError::runtime(format!("Failed to write SVG {}: {e}", out_path.display()))
        })?;
        w.flush().map_err(|e| {
            crate::CadError::runtime(format!("Failed to flush SVG {}: {e}", out_path.display()))
        })?;
        bytes
    };
    crate::cache_version::persist_named_temp_with_umask(tmp_file, out_path).map_err(|e| {
        crate::CadError::runtime(format!(
            "Failed to finalize SVG {}: {}",
            out_path.display(),
            e.error
        ))
    })?;
    Ok(total_bytes)
}

fn resolve_svg_fallback_and_tags(
    ir: &RichSceneIR,
    probe: &crate::ProbeInfo,
    degraded_reasons: &mut Vec<String>,
) -> Option<String> {
    let mut fallback_reason: Option<String> = None;
    if probe.tianzheng_suspected {
        fallback_reason = Some("tianzheng_suspected".to_string());
    } else if probe.unknown_entities > 0 {
        fallback_reason = Some(format!("unknown_entities={}", probe.unknown_entities));
    } else if ir.unsupported_count > 0 {
        for &k in &ir.unsupported_kinds {
            if matches!(k, "IMAGE" | "UNDERLAY" | "UNKNOWN") {
                fallback_reason = Some(format!("unsupported_{k}"));
                break;
            }
        }
    }
    if ir.unsupported_count > 0
        && ir
            .unsupported_kinds
            .iter()
            .any(|&k| matches!(k, "IMAGE" | "UNDERLAY"))
    {
        let kinds = ir
            .unsupported_kinds
            .iter()
            .filter(|&&k| matches!(k, "IMAGE" | "UNDERLAY"))
            .copied()
            .collect::<Vec<_>>()
            .join(",");
        let tag = format!("svg_unsupported_entities({kinds})");
        if !degraded_reasons.iter().any(|r| r == &tag) {
            degraded_reasons.push(tag);
        }
    }
    fallback_reason
}

fn validate_svg_bbox(bbox_override: Option<(f64, f64, f64, f64)>) -> Result<(), crate::CadError> {
    if let Some(b) = bbox_override {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err(crate::CadError::invalid_bbox(
                "InvalidBBox: bbox coordinates must be finite numbers",
            ));
        }
    }
    Ok(())
}

pub(crate) struct PreparedWebRichIr {
    pub doc: Arc<acadrust::CadDocument>,
    pub probe: crate::ProbeInfo,
    pub xref_status: Vec<crate::fidelity_ext::XrefStatusItem>,
    pub ir: RichSceneIR,
    pub vp: SvgViewport,
    pub lut: PaletteLut,
    pub font: Option<Arc<Font>>,
    pub font_source: Option<String>,
    pub scene_bbox: (f64, f64, f64, f64),
    pub visible_entities: usize,
    pub degraded_reasons: Vec<String>,
}

pub(crate) fn prepare_rich_ir_for_svg(
    svg_opts: &SvgExportMemOpts<'_>,
) -> Result<PreparedWebRichIr, crate::CadError> {
    prepare_rich_ir_for_svg_opts(svg_opts, true)
}

pub(crate) fn prepare_rich_ir_for_svg_opts(
    svg_opts: &SvgExportMemOpts<'_>,
    decode_rasters: bool,
) -> Result<PreparedWebRichIr, crate::CadError> {
    validate_svg_bbox(svg_opts.bbox_override)?;
    let path = Path::new(svg_opts.path);
    let (doc, mut probe, _doc_hit) = load_cached_doc(path)?;
    let mut degraded_reasons: Vec<String> = Vec::new();
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    let prepared = PreparedLayout::prepare_render(&doc, path, svg_opts.layout, crate::rich_ir::normalize::RenderFrame {
        auto_rotate: svg_opts.auto_rotate,
        need_bbox: svg_opts.bbox_override.is_none(),
        shx_dir: svg_opts.shx_dir,
    })?;
    // Project onto the sheet actually drawn, so an all-pages cache entry reports its scale.
    probe.project_layout(&prepared.raw_layout);
    let scene_bbox = if let Some(b) = svg_opts.bbox_override {
        (b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3))
    } else {
        prepared.smart_bbox.ok_or_else(|| {
            crate::CadError::empty_drawing(
                "EmptyFile: no drawable entities or non-empty bounding box in layout",
            )
        })?
    };
    let target_bbox = prepared.framed_bbox(svg_opts.bbox_override).ok_or_else(|| {
        crate::CadError::empty_drawing(
            "EmptyFile: no drawable entities or non-empty bounding box in layout",
        )
    })?;
    crate::error_classify::validate_theme_typed(svg_opts.theme)?;
    let theme_mode = ThemeMode::parse(svg_opts.theme);
    let ctb_map = match svg_opts.ctb_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(cp) => match crate::ctb::parse_ctb_file_checked(Path::new(cp)) {
            Ok(m) => Some(m),
            Err(err) => {
                degraded_reasons.push(format!("ctb_unreadable({cp}: {err})"));
                None
            }
        },
        None => None,
    };
    let vp = SvgViewport::new(target_bbox, svg_opts.max_px, prepared.ucs_deg);
    let lut = PaletteLut::new_with_ctb(theme_mode, ctb_map.as_ref());
    let layer_filter = svg_opts.layers.and_then(|ls| {
        let s: std::collections::HashSet<String> = ls
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        if s.is_empty() { None } else { Some(s) }
    });
    let opts = RichBuildOptions {
        px_per_unit: vp.scale,
        cull_bbox: Some([target_bbox.0, target_bbox.1, target_bbox.2, target_bbox.3]),
        view_span_world: ((vp.width.max(vp.height) as f64) / vp.scale.max(1e-9)) * 2.0,
        allow_subpixel_cull: true,
        allow_mega_guard: true,
        text_only: false,
        expand_complex_linetypes: true,
        generate_hatch_patterns: true,
        decode_rasters,
        shx_dir: svg_opts.shx_dir.map(String::from),
        layer_filter,
        include_nonplot: false,
        skip_acis_wireframe: false,
        shaded_3d_handles: None,
        allow_raster_lod: false,
    };
    let (font_pair, font_warn) = crate::render::load_font_with_source_checked(svg_opts.font_path);
    if let Some(w) = font_warn {
        degraded_reasons.push(w);
    }
    let font_source = font_pair.as_ref().map(|(_, s)| s.clone());
    let font = font_pair.map(|(f, _)| f);
    let ir = build_rich_scene_ir_prepared_with_font(&doc, path, &prepared, &opts, font.as_deref());
    ir.check_publish_limits()?;
    let visible_entities = prepared.visible_entities;
    Ok(PreparedWebRichIr {
        doc,
        probe,
        xref_status,
        ir,
        vp,
        lut,
        font,
        font_source,
        scene_bbox,
        visible_entities,
        degraded_reasons,
    })
}

fn export_svg_core<F>(
    svg_opts: &SvgExportMemOpts<'_>,
    out_path_label: &str,
    write_svg: F,
) -> Result<SvgExportOutcome, crate::CadError>
where
    F: FnOnce(&SvgEmitter<'_>, SvgViewport, &str) -> Result<usize, crate::CadError>,
{
    let mut prep = prepare_rich_ir_for_svg(svg_opts)?;
    let path = Path::new(svg_opts.path);
    let mut emitter = SvgEmitter::new(
        &prep.ir,
        &prep.vp,
        &prep.lut,
        prep.font.as_deref(),
        prep.visible_entities > 60_000,
        prep.visible_entities > 250_000,
    );
    emitter.emit_all();
    emitter.flush_open_stroke();

    let bg_hex = if prep.lut.theme == ThemeMode::Dark {
        "#000000"
    } else {
        "#ffffff"
    };
    let byte_len = write_svg(&emitter, prep.vp, bg_hex)?;
    prep.ir.hatch_limits.append_reason(&mut prep.degraded_reasons);
    crate::append_render_doc_degraded_reasons(
        &mut prep.degraded_reasons,
        &prep.doc,
        &prep.probe,
        &prep.xref_status,
        None,
        Some(path),
        prep.ir.block_skips(),
    );
    prep.ir.linetype_rep_limits.append_reason(&mut prep.degraded_reasons);
    let fallback_reason = resolve_svg_fallback_and_tags(&prep.ir, &prep.probe, &mut prep.degraded_reasons);
    prep.ir.wide_dash_fallbacks.append_reasons(&mut prep.degraded_reasons);
    let degraded = !prep.degraded_reasons.is_empty();
    Ok(SvgExportOutcome {
        ok: true,
        out_path: out_path_label.to_string(),
        layout: prep.ir.active_layout.clone(),
        width: prep.vp.width,
        height: prep.vp.height,
        size_kb: ((byte_len as f64 / 1024.0) * 100.0).round() / 100.0,
        elements_written: emitter.elements_written,
        text_elements: emitter.text_elements,
        bbox: crate::round_bbox4_like_inspect([
            prep.scene_bbox.0,
            prep.scene_bbox.1,
            prep.scene_bbox.2,
            prep.scene_bbox.3,
        ]),
        unsupported_count: prep.ir.unsupported_count,
        unsupported_kinds: prep.ir.unsupported_kinds.iter().map(|s| (*s).to_string()).collect(),
        recommend_fallback: fallback_reason.is_some(),
        fallback_reason,
        font_source: prep.font_source,
        degraded,
        degraded_reasons: prep.degraded_reasons,
    })
}

/// Export a CAD drawing (or cropped region) directly to an in-memory UTF-8 SVG byte buffer.
pub fn export_svg_to_vec(
    opts: &SvgExportMemOpts<'_>,
) -> Result<(SvgExportOutcome, Vec<u8>), crate::CadError> {
    let mut bytes = Vec::new();
    let outcome = export_svg_core(opts, "", |emitter, vp, bg_hex| {
        stream_svg_document(&mut bytes, emitter, vp, bg_hex)
            .map_err(|e| crate::CadError::runtime(format!("Failed to write SVG to memory: {e}")))
    })?;
    Ok((outcome, bytes))
}

/// Export a CAD drawing (or cropped region) as a self-contained, layer-grouped vector SVG.
pub fn export_svg(svg_opts: &SvgExportOpts<'_>) -> Result<SvgExportOutcome, String> {
    validate_svg_bbox(svg_opts.bbox_override).map_err(String::from)?;
    let path = Path::new(svg_opts.path);
    let out_path = Path::new(svg_opts.out_svg_path);
    crate::writeback::refuse_source_overwrite(&[path], out_path).map_err(String::from)?;
    let mem_opts = SvgExportMemOpts::from(svg_opts);
    export_svg_core(&mem_opts, svg_opts.out_svg_path, |emitter, vp, bg_hex| {
        write_svg_atomic_file(out_path, emitter, vp, bg_hex)
    })
    .map_err(String::from)
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::render_file_ex;
    use acadrust::entities::mtext::AttachmentPoint;
    use acadrust::entities::{Circle, Insert, Line, MText, Text};
    use acadrust::tables::BlockRecord;
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};

    /// Thin clipped slivers stay visible ink for occlusion, yet remain too small to
    /// export as labels of their own (#1469).
    #[test]
    fn slivers_are_visible_ink_but_not_labels() {
        let vp = SvgViewport::from_rendered([0.0, 0.0, 100.0, 100.0], 100, 100, 0.0);
        let regions = [crate::rich_ir::ClipRegion {
            polygon_world: vec![[10.0, 10.0], [90.0, 10.0], [90.0, 90.0], [10.0, 90.0]],
            inverted: false,
            parent_clip: None,
        }];
        let clipper = LabelClipper::new(&vp, &regions);
        let (ex, _) = vp.to_px_f64(10.0, 50.0);
        let w = f64::from(vp.width);
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        for (clip_id, edge) in [(Some(0), ex), (None, 0.0)] {
            // 0.3 px of the run lies inside the clip or the canvas.
            let sliver = (edge - 20.0, 40.0, edge + 0.3, 50.0);
            let [x0, _, x1, _] = clipper.visible_box(sliver, clip_id).unwrap();
            assert!(near(x0, edge) && near(x1, edge + 0.3), "{clip_id:?}: {x0} {x1}");
            assert!(x1 > x0);
            assert!(x1 - x0 < crate::render::ClipSpace::min_visible_extent(&vp));
            // The text culler drops the clipped sliver, yet occlusion still counts it.
            if clip_id.is_some() {
                assert_eq!(clipper.clipped_bounds([edge - 20.0, 40.0, edge + 0.3, 50.0], clip_id), None);
            }
            // Touching or ending outside the edge leaves no ink.
            assert_eq!(clipper.visible_box((edge - 20.0, 40.0, edge, 50.0), clip_id), None);
            assert_eq!(clipper.visible_box((edge - 20.0, 40.0, edge - 0.1, 50.0), clip_id), None);
        }
        // The right canvas edge and non-finite boxes.
        let [x0, _, x1, _] = clipper.visible_box((w - 0.3, 40.0, w + 20.0, 50.0), None).unwrap();
        assert!(near(x0, w - 0.3) && near(x1, w));
        assert_eq!(clipper.visible_box((w, 40.0, w + 20.0, 50.0), None), None);
        assert_eq!(clipper.visible_box((f64::NAN, 40.0, 10.0, 50.0), None), None);
        // Inside the clip the box is returned unchanged.
        let got = clipper.visible_box((ex + 5.0, 40.0, ex + 25.0, 50.0), Some(0)).unwrap();
        for (a, b) in got.into_iter().zip([ex + 5.0, 40.0, ex + 25.0, 50.0]) {
            assert!(near(a, b), "{got:?}");
        }
    }

    /// #1715: an off-canvas non-inverted XCLIP/VPCLIP is empty rather than "no clip", an
    /// off-canvas inverted clip and a degenerate one inherit their parent, and an empty
    /// parent empties its children, like the PNG backend's `CachedClipMask`.
    #[test]
    fn off_canvas_clips_resolve_to_empty_or_their_parent_instead_of_failing_open() {
        // 100 world units over 1000 px: a clip at x 0..100 lands ~20000 px left of the
        // canvas, beyond the 4096 px margin of `clip_rect`.
        let vp = SvgViewport::from_rendered([2000.0, 0.0, 2100.0, 100.0], 1000, 1000, 0.0);
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| -> Vec<[f64; 2]> {
            vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
        };
        let region = |polygon_world: Vec<[f64; 2]>, inverted: bool, parent_clip: Option<u32>| {
            crate::rich_ir::ClipRegion { polygon_world, inverted, parent_clip }
        };
        let regions = [
            // 0: on-screen paper viewport.
            region(rect(2000.0, 0.0, 2050.0, 100.0), false, None),
            // 1: off-screen model-space XCLIP.
            region(rect(0.0, 0.0, 100.0, 100.0), false, None),
            // 2: off-screen XCLIP nested in the viewport.
            region(rect(-5000.0, 10.0, -4990.0, 20.0), false, Some(0)),
            // 3: off-screen inverted XCLIP keeps the viewport.
            region(rect(0.0, 0.0, 100.0, 100.0), true, Some(0)),
            // 4: degenerate XCLIP keeps the viewport.
            region(vec![[0.0, 0.0], [1.0, 1.0]], false, Some(0)),
            // 5: on-screen child of an empty clip stays empty.
            region(rect(2010.0, 10.0, 2020.0, 20.0), false, Some(2)),
            // 6: on-screen child of the viewport nests under it.
            region(rect(2010.0, 10.0, 2020.0, 20.0), false, Some(0)),
            // 7: off-screen inverted XCLIP with no parent clips nothing.
            region(rect(0.0, 0.0, 100.0, 100.0), true, None),
            // 8: off canvas (x -1000..-500 px) but inside the 4096 px margin: empty, like
            //    PNG/vello's canvas bbox test, so no `<clipPath>` is written for it.
            region(rect(1900.0, 0.0, 1950.0, 100.0), false, Some(0)),
            // 9: the same region inverted keeps the viewport.
            region(rect(1900.0, 0.0, 1950.0, 100.0), true, Some(0)),
            // 10: on-screen child of the in-margin empty clip stays empty.
            region(rect(2010.0, 10.0, 2020.0, 20.0), false, Some(8)),
            // 11: on canvas (x 600..700 px) but disjoint from the viewport (x 0..500 px):
            //     empty, like PNG's `Masked` rect intersection.
            region(rect(2060.0, 10.0, 2070.0, 20.0), false, Some(0)),
            // 12: only touching the viewport's edge (x 500..600 px) leaves no area: empty.
            region(rect(2050.0, 10.0, 2060.0, 20.0), false, Some(0)),
            // 13: an inverted child of the viewport keeps the viewport's rect and nests.
            region(rect(2060.0, 10.0, 2070.0, 20.0), true, Some(0)),
        ];
        let (defs, ids) = resolve_svg_clips(&regions, &vp);
        let path = |s: &str| SvgClip::Path(s.to_owned());
        assert_eq!(
            ids,
            vec![
                path("ir_clip_0"),
                SvgClip::Empty,
                SvgClip::Empty,
                path("ir_clip_0"),
                path("ir_clip_0"),
                SvgClip::Empty,
                path("ir_clip_6"),
                SvgClip::Unclipped,
                SvgClip::Empty,
                path("ir_clip_0"),
                SvgClip::Empty,
                SvgClip::Empty,
                SvgClip::Empty,
                path("ir_clip_13"),
            ]
        );
        assert_eq!(defs.matches("<clipPath ").count(), 3, "{defs}");
        assert!(defs.contains("<clipPath id=\"ir_clip_0\"><path "), "{defs}");
        assert!(defs.contains("<clipPath id=\"ir_clip_6\" clip-path=\"url(#ir_clip_0)\"><path "), "{defs}");
        assert!(defs.contains("<clipPath id=\"ir_clip_13\" clip-path=\"url(#ir_clip_0)\" clip-rule=\"evenodd\">"), "{defs}");
    }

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
        doc.add_entity(EntityType::Text(Box::new(blk_txt))).unwrap();

        let mut l1 = Line::default();
        l1.start = Vector3::new(0.0, 0.0, 0.0);
        l1.end = Vector3::new(200.0, 100.0, 0.0);
        doc.add_entity(EntityType::Line(l1)).unwrap();

        let mut t1 = Text::default();
        t1.value = "ROOM-101".to_string();
        t1.insertion_point = Vector3::new(50.0, 40.0, 0.0);
        t1.height = 8.0;
        t1.width_factor = 0.85;
        doc.add_entity(EntityType::Text(Box::new(t1))).unwrap();

        let mut t_out = Text::default();
        t_out.value = "OUTSIDE_CROP".to_string();
        t_out.insertion_point = Vector3::new(500.0, 500.0, 0.0);
        t_out.height = 8.0;
        doc.add_entity(EntityType::Text(Box::new(t_out))).unwrap();

        let ins = Insert::new("TAG_BLK", Vector3::new(20.0, 20.0, 0.0));
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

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

        let labels_out = export_labels_json(&SvgLabelOpts {
            path: dxf_path.to_str().unwrap(),
            out_json_path: json_path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            bbox_override: Some(crop_box),
            rendered_width: render_out.width,
            rendered_height: render_out.height,
            rendered_bbox: render_out.bbox,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();

        assert!(labels_out.ok);
        assert_eq!(labels_out.image_width, render_out.width);
        assert_eq!(labels_out.image_height, render_out.height);
        assert!(labels_out.labels.iter().any(|l| l.text == "ROOM-101"));
        assert!(labels_out.labels.iter().any(|l| l.text == "BLK_LABEL"));
        assert!(!labels_out.labels.iter().any(|l| l.text == "OUTSIDE_CROP"));

        let vp = SvgViewport::new(crop_box, 800, 0.0);
        assert_eq!(vp.width, render_out.width);
        assert_eq!(vp.height, render_out.height);
        let (expected_px, expected_py) = vp.to_svg_px(50.0, 40.0);
        let item = labels_out.labels.iter().find(|l| l.text == "ROOM-101").unwrap();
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
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();

        let mut m = MText::default();
        m.common.layer = "ANNO & <TAGS>".to_string();
        m.value = "NOTE_LINE".to_string();
        m.insertion_point = Vector3::new(40.0, 60.0, 0.0);
        m.height = 5.0;
        m.rectangle_width = 0.0;
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();

        DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();

        let outcome = export_svg(&SvgExportOpts {
            path: dxf_path.to_str().unwrap(),
            out_svg_path: svg_path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "color",
            bbox_override: None,
            max_px: 800,
            ctb_path: None,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();

        assert!(outcome.ok);
        assert!(outcome.elements_written >= 4);
        assert_eq!(outcome.text_elements, 2);

        let svg = fs::read_to_string(&svg_path).unwrap();
        assert!(svg.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(svg.contains("<rect width="));
        assert!(svg.contains("fill=\"#ffffff\""));
        assert!(svg.contains(
            "<g data-layer=\"WALLS\" fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\">"
        ));
        assert!(svg.contains("<g data-layer=\"ANNO &amp; &lt;TAGS&gt;\""));
        assert!(svg.contains("<circle "));
        assert!(svg.contains("<text "));
        assert!(svg.contains("A&amp;B &lt;101&gt;"));
        assert!(svg.contains("transform=\"rotate("));
        assert!(svg.trim_end().ends_with("</svg>"));

        let (mem_outcome, mem_bytes) = export_svg_to_vec(&SvgExportMemOpts {
            path: dxf_path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "color",
            bbox_override: None,
            max_px: 800,
            ctb_path: None,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();
        assert_eq!(mem_bytes, svg.as_bytes());
        assert_eq!(mem_outcome.width, outcome.width);
        assert_eq!(mem_outcome.height, outcome.height);
        assert_eq!(mem_outcome.bbox, outcome.bbox);
        assert_eq!(mem_outcome.elements_written, outcome.elements_written);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_labels_keep_sub_1_5px_text_like_the_renderers() {
        // #1366: 400 units at 1200 px -> 2.85 px/unit; 0.3 -> 1.09 px, 0.1 -> 0.36 px em height.
        let dir = std::env::temp_dir().join(format!("cadpeek_labels_small_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dxf_path = dir.join("small.dxf");
        let json_path = dir.join("small.json");
        let mut doc = CadDocument::new();
        let mut frame = Line::default();
        frame.start = Vector3::new(0.0, 0.0, 0.0);
        frame.end = Vector3::new(400.0, 200.0, 0.0);
        doc.add_entity(EntityType::Line(frame)).unwrap();
        // Negatives: 0.04 -> 0.12 px cap (< 0.15 px) and a lone "1" at 0.2 (0.77 px em, < 1 px wide)
        // get no greeking bar in the PNG, so they must get no label either.
        for (value, y, h) in [
            ("EL+12.30", 150.0, 0.3),
            ("EQUIP-TAG-P-01", 100.0, 0.1),
            ("BIG", 50.0, 10.0),
            ("NOINK", 120.0, 0.04),
            ("1", 80.0, 0.2),
        ] {
            let mut t = Text::default();
            t.value = value.to_string();
            t.insertion_point = Vector3::new(20.0, y, 0.0);
            t.height = h;
            doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();
        let bbox = [0.0, 0.0, 400.0, 200.0];
        let out = export_labels_json(&SvgLabelOpts {
            path: dxf_path.to_str().unwrap(),
            out_json_path: json_path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            bbox_override: Some((0.0, 0.0, 400.0, 200.0)),
            rendered_width: 1200,
            rendered_height: 600,
            rendered_bbox: bbox,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();
        let get = |want: &str| {
            let l = out.labels.iter().find(|l| l.text == want);
            l.unwrap_or_else(|| panic!("{want} missing from labels")).clone()
        };
        assert!(get("BIG").height_px >= 3.0);
        let vp = SvgViewport::new((0.0, 0.0, 400.0, 200.0), 1200, 0.0);
        for (want, y, h) in [("EL+12.30", 150.0, 0.3), ("EQUIP-TAG-P-01", 100.0, 0.1)] {
            let l = get(want);
            // Greeked runs report their true em height, not the 3 px glyph floor.
            let em = crate::rich_ir::text_layout::screen_em_px(h, vp.scale);
            assert!((l.height_px - em).abs() < 0.01, "{want} height_px {}", l.height_px);
            // The box is the PNG's greeking bar (anchor -> run end at mid cap height)
            // padded by the bar width, not a 3 px glyph measurement.
            let [x0, y0, x1, y1] = l.pixel_bbox;
            let bar_w = f64::from((h * vp.scale).clamp(0.55, 1.5) as f32);
            let (ax, ay) = vp.to_svg_px(20.0, y + 0.5 * h);
            assert!((x0 - (ax - bar_w)).abs() < 0.02, "{want} x0 {x0} vs {}", ax - bar_w);
            assert!((y0 - (ay - bar_w)).abs() < 0.02 && (y1 - (ay + bar_w)).abs() < 0.02, "{want} bbox {:?}", l.pixel_bbox);
            assert!(x1 > ax + bar_w + 1.0, "{want} bbox {:?}", l.pixel_bbox);
        }
        for absent in ["NOINK", "1"] {
            assert!(out.labels.iter().all(|l| l.text != absent), "{absent} has no ink but got a label");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    fn shx_test_measurer(vp: &SvgViewport) -> LabelMeasurer<'_> {
        let mut reg = crate::shx_font::ShxFontRegistry::default();
        reg.register_font(
            crate::shx_font::ShxFont::parse("simplex", &acadrust::render::acadrust_shx()[..])
                .expect("parse bundled simplex.shx"),
        );
        LabelMeasurer {
            vp,
            shx_registry: Arc::new(reg),
            font: crate::render::load_font(None),
            fallback_fonts: None,
            glyph_metrics_cache: HashMap::new(),
        }
    }

    fn shx_placement(text: &str, h: f64) -> TextPlacement<'_> {
        TextPlacement {
            text,
            anchor_world: [20.0, 100.0],
            height_world: h,
            rot_rad: 0.0,
            width_factor: 1.0,
            align_x: 0.0,
            align_y: 0.0,
            underlined: false,
            primary_font: "simplex.shx",
            big_font: "",
            alpha: 255,
        }
    }

    #[test]
    fn test_shx_labels_share_the_raster_hybrid_layout() {
        // #1366 review: an SHX run with no bigfont and CJK. The PNG advances SHX-missing chars
        // by the TTF/fallback chain (`layout_shx_hybrid`), not the SHX engine's fixed 1.0·h, so
        // the label's greeking bar, alignment shift and `w_px < 1` gate must use that width too.
        let vp = SvgViewport::new((0.0, 0.0, 400.0, 200.0), 1200, 0.0);
        let mut m = shx_test_measurer(&vp);
        let reg = Arc::clone(&m.shx_registry);
        let font = m.font.clone();
        let fallbacks = crate::render::load_fallback_fonts(None);
        let shx_has = |ch: char, h: f64| {
            reg.get("simplex")
                .and_then(|f| f.encode_char(ch).and_then(|c| f.decode_glyph(c, h, 1.0)))
                .is_some()
        };

        for text in ["AB中文", "X\t中", "中A"] {
            let h = 0.3; // 0.3 * 3 px/unit * EM_PER_HEIGHT < 1.5 px -> greeked
            let pl = shx_placement(text, h);
            let hybrid = crate::render::layout_shx_for_raster(&reg, &pl, font.as_deref(), &fallbacks)
                .unwrap_or_else(|| panic!("{text:?}: ASCII strokes expected from simplex"));
            // Width from first principles: the SHX engine's run with each SHX-missing char's
            // fixed advance swapped for the raster's TTF/fallback advance.
            let expanded: String = crate::render::expand_single_line_tabs(text, 512).into_iter().collect();
            let (_, legacy_w) = reg.layout_shx_text(&expanded, "simplex.shx", "", h, 1.0).unwrap();
            let swap: f64 = expanded
                .chars()
                .filter(|&ch| ch != ' ' && !shx_has(ch, h))
                .map(|ch| {
                    let fixed = if ch.is_ascii() { 0.6 * h } else { h };
                    crate::render::shx_missing_char_advance(font.as_deref(), &fallbacks, ch, h, 1.0) - fixed
                })
                .sum();
            assert!(
                (hybrid.total_width - (legacy_w + swap)).abs() < 1e-9,
                "{text:?}: hybrid {} vs legacy {legacy_w} + {swap}",
                hybrid.total_width
            );
            let label = m.measure_line_screen_bbox(&pl);
            assert_eq!(label, m.greeking_bar_screen_bbox(&pl, hybrid.total_width), "{text:?}");
            assert!(label.is_some(), "{text:?}: PNG strokes a greeking bar, so a label is expected");
            if swap.abs() > 0.01 * h {
                assert_ne!(label, m.greeking_bar_screen_bbox(&pl, legacy_w), "{text:?}");
            }
        }

        // Whitespace-only SHX run: no strokes, so the PNG (and now the label) take the TTF path.
        let blank = shx_placement("   ", 0.3);
        assert!(crate::render::layout_shx_for_raster(&reg, &blank, font.as_deref(), &fallbacks).is_none());
        let expect_blank = font.as_deref().and_then(|f| {
            let w = crate::render::greeking_ttf_width_world(f, "   ", 0.3, 1.0);
            m.greeking_bar_screen_bbox(&blank, w)
        });
        assert_eq!(m.measure_line_screen_bbox(&blank), expect_blank);

        // Legible run: the box covers the SHX strokes and every TTF fallback span the PNG draws,
        // placed at the hybrid layout's offsets.
        let pl = shx_placement("AB中文", 10.0);
        let hybrid = crate::render::layout_shx_for_raster(&reg, &pl, font.as_deref(), &fallbacks).unwrap();
        let [x0, y0, x1, y1] = {
            let b = m.measure_line_screen_bbox(&pl).expect("legible SHX run must get a box");
            [b.0, b.1, b.2, b.3]
        };
        for span in &hybrid.fallback_spans {
            let span_pl = TextPlacement {
                text: &span.text,
                anchor_world: [20.0 + span.x_offset, 100.0],
                primary_font: "",
                ..pl
            };
            if let Some(s) = m.measure_line_screen_bbox(&span_pl) {
                assert!(s.0 >= x0 - 1e-9 && s.1 >= y0 - 1e-9 && s.2 <= x1 + 1e-9 && s.3 <= y1 + 1e-9,
                    "span {:?} box {s:?} outside label [{x0}, {y0}, {x1}, {y1}]", span.text);
            }
        }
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

        let mut t_cjk = Text::default();
        t_cjk.value = "污水处理系统布置及规模一览表".to_string();
        t_cjk.insertion_point = Vector3::new(20.0, 150.0, 0.0);
        t_cjk.height = 10.0;
        t_cjk.width_factor = 0.70;
        doc.add_entity(EntityType::Text(Box::new(t_cjk))).unwrap();

        let mut t_tiny = Text::default();
        t_tiny.value = "W10".to_string();
        t_tiny.insertion_point = Vector3::new(20.0, 110.0, 0.0);
        t_tiny.height = 0.7;
        t_tiny.width_factor = 0.85;
        doc.add_entity(EntityType::Text(Box::new(t_tiny))).unwrap();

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

        let labels_out = export_labels_json(&SvgLabelOpts {
            path: dxf_path.to_str().unwrap(),
            out_json_path: json_path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            bbox_override: Some(crop_box),
            rendered_width: render_out.width,
            rendered_height: render_out.height,
            rendered_bbox: render_out.bbox,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();

        let (font_bytes, font_idx) = crate::render::load_font_bytes(None).expect("system CJK font");
        let font = crate::lazy_font::LazyFont::from_bytes(font_bytes, font_idx).unwrap();
        let vp = SvgViewport::from_rendered(render_out.bbox, render_out.width, render_out.height, 0.0);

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

        let wrap_item = labels_out
            .labels
            .iter()
            .find(|l| l.text.contains("三级沉淀池"))
            .unwrap();
        let wrap_w = (wrap_item.pixel_bbox[2] - wrap_item.pixel_bbox[0]) as f32;
        let px_h_wrap = ((8.0 * vp.scale * 1.28) as f32).clamp(3.0, 112.0);
        let q_wrap = (px_h_wrap.round() as u16).clamp(3, 112) as f32;
        let s = "三级沉淀池+混凝剂、助凝剂";
        let spans = crate::decode_ctx::DocDecodeCtx::default_western().decode_mtext_spans(s, "");
        let mut m = MText::default();
        m.rectangle_width = 55.0;
        let layout = crate::rich_ir::text_layout::layout(&m, &spans, 8.0, 0.78, Some(&font));
        assert!(layout.runs.len() >= 2);
        let max_line_adv = layout.runs.iter().map(|run| {
            run.text.chars()
                .map(|c| font.metrics(c, q_wrap).advance_width * 0.78)
                .sum::<f32>()
        }).fold(0.0f32, f32::max);
        assert!(
            wrap_w >= max_line_adv - 0.5,
            "Wrapped MTEXT width {wrap_w} < max wrapped line fontdue advance {max_line_adv}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
