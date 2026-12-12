//! Pure-Rust Pixel-Space Label Box Exporter (`--labels-json`) and
//! Layer-Grouped Vector SVG Exporter (`export_svg_rs`).
//!
//! Powered directly by the single unified `RichSceneIR` frontend (`rich_ir::normalize`) —
//! zero duplicated CAD entity walkers, automatically inheriting `SORTENTSTABLE` draw order,
//! XREF, XCLIP, non-rectangular VPCLIP, complex linetypes, `explode()`, and SHX font styles.

use crate::ctb::parse_ctb_file;
use crate::render::{
    cached_shx_registry, load_cached_doc, load_font, resolve_linetype_dash_vector, PaletteLut,
    ThemeMode,
};
use crate::rich_ir::{
    build_rich_scene_ir_prepared, ClipRegion, PreparedLayout, RichBuildOptions, RichFillRule,
    RichPrimitive, RichSceneIR, StyleEntry,
};
use crate::rot_xy;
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

#[derive(Clone, Copy, Debug)]
struct SvgViewport {
    xmin: f64,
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
    fn to_px_f64(&self, wx: f64, wy: f64) -> (f64, f64) {
        let (rx, ry) = self.world_to_rotated(wx, wy);
        (
            self.ox + (rx - self.xmin) * self.scale,
            self.oy + (self.ymax - ry) * self.scale,
        )
    }

    #[inline]
    fn clip_rect(&self) -> [f64; 4] {
        [-256.0, -256.0, self.width as f64 + 256.0, self.height as f64 + 256.0]
    }

    #[inline]
    fn to_px(&self, wx: f64, wy: f64) -> (f64, f64) {
        let (px, py) = self.to_px_f64(wx, wy);
        (px.clamp(-100_000.0, 100_000.0), py.clamp(-100_000.0, 100_000.0))
    }

    #[inline]
    fn ucs_rad(&self) -> f64 {
        if self.do_rot {
            -self.sin_a.atan2(self.cos_a)
        } else {
            0.0
        }
    }

    fn clip_rect_for(&self, clips: &[ClipRegion], clip_id: Option<u32>) -> Option<(f64, f64, f64, f64)> {
        let mut cur = clip_id;
        let mut acc: Option<(f64, f64, f64, f64)> = None;
        let mut guard = 0usize;
        while let Some(id) = cur {
            if guard >= 16 {
                break;
            }
            guard += 1;
            let Some(reg) = clips.get(id as usize) else {
                break;
            };
            if !reg.inverted && reg.polygon_world.len() >= 3 {
                let (mut x0, mut y0, mut x1, mut y1) =
                    (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
                for p in &reg.polygon_world {
                    let (px, py) = self.to_px(p[0], p[1]);
                    if px.is_finite() && py.is_finite() {
                        x0 = x0.min(px);
                        y0 = y0.min(py);
                        x1 = x1.max(px);
                        y1 = y1.max(py);
                    }
                }
                if x0 <= x1 && y0 <= y1 {
                    let w = self.width as f64;
                    let h = self.height as f64;
                    let r = (x0.clamp(0.0, w), y0.clamp(0.0, h), x1.clamp(0.0, w), y1.clamp(0.0, h));
                    acc = Some(match acc {
                        Some((ax0, ay0, ax1, ay1)) => (ax0.max(r.0), ay0.max(r.1), ax1.min(r.2), ay1.min(r.3)),
                        None => r,
                    });
                }
            }
            cur = reg.parent_clip;
        }
        acc
    }
}

// ---------------------------------------------------------------------------
// XML / Formatting Helpers
// ---------------------------------------------------------------------------

/// Escapes XML 1.0 special characters and strips invalid control characters.
pub fn escape_xml(s: &str) -> String {
    if !s
        .bytes()
        .any(|b| matches!(b, b'&' | b'<' | b'>' | b'"' | b'\'') || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')))
    {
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

struct LabelMeasurer<'a> {
    vp: &'a SvgViewport,
    shx_registry: Arc<crate::shx_font::ShxFontRegistry>,
    font: Option<Arc<Font>>,
    glyph_metrics_cache: HashMap<(char, u16), Metrics>,
}

impl<'a> LabelMeasurer<'a> {
    #[allow(clippy::too_many_arguments)]
    fn measure_line_screen_bbox(
        &mut self,
        primary_font: &str,
        big_font: &str,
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
        if !primary_font.is_empty() || !big_font.is_empty() {
            let expanded_shx: String = crate::render::expand_single_line_tabs(text, 512)
                .into_iter()
                .collect();
            if let Some((polylines, total_w)) = self.shx_registry.layout_shx_text(
                &expanded_shx,
                primary_font,
                big_font,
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
                if !sx0.is_finite() && total_w > 0.0 {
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

        let chars = crate::render::expand_single_line_tabs(text, 512);
        if chars.is_empty() {
            return None;
        }

        let mut is_multi_sp = vec![false; chars.len()];
        let mut idx = 0usize;
        while idx < chars.len() {
            if chars[idx] == ' ' {
                let st = idx;
                while idx < chars.len() && chars[idx] == ' ' {
                    idx += 1;
                }
                if idx - st >= 2 {
                    for slot in &mut is_multi_sp[st..idx] {
                        *slot = true;
                    }
                }
            } else {
                idx += 1;
            }
        }
        let mut total_w = 0.0f32;
        let cad_adv = |i: usize, ch: char, adv: f32| -> f32 {
            let scaled = adv * wf;
            if ch == ' ' && is_multi_sp.get(i).copied().unwrap_or(false) {
                scaled.max((quant_h as f32) * 0.56 * wf)
            } else {
                scaled
            }
        };
        for (i, &ch) in chars.iter().enumerate() {
            let m = *self
                .glyph_metrics_cache
                .entry((ch, quant_h))
                .or_insert_with(|| font.metrics(ch, quant_h as f32));
            total_w += cad_adv(i, ch, m.advance_width);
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
            pen_x += cad_adv(i, ch, m.advance_width);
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
    fn build_item(
        &self,
        text: String,
        etype: &str,
        layer: String,
        handle: Option<String>,
        anchor_world: [f64; 2],
        screen_box: (f64, f64, f64, f64),
        height_world: f64,
        clip_rect_px: Option<(f64, f64, f64, f64)>,
    ) -> Option<PixelLabelItem> {
        if text.is_empty() {
            return None;
        }
        let (raw_x0, raw_y0, raw_x1, raw_y1) = screen_box;
        if !(raw_x0.is_finite() && raw_y0.is_finite() && raw_x1.is_finite() && raw_y1.is_finite()) {
            return None;
        }
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        if raw_x1 < 0.0 || raw_x0 > wf || raw_y1 < 0.0 || raw_y0 > hf {
            return None;
        }
        let (mut px0, mut py0, mut px1, mut py1) = (raw_x0, raw_y0, raw_x1, raw_y1);
        if let Some((cx0, cy0, cx1, cy1)) = clip_rect_px {
            if px1 < cx0 || px0 > cx1 || py1 < cy0 || py0 > cy1 {
                return None;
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
        if px1 - px0 < 0.5 || py1 - py0 < 0.5 {
            return None;
        }
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        let r4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
        let h_px = (height_world.abs() * self.vp.scale * 1.28).clamp(3.0, 112.0);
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
    let prepared = PreparedLayout::prepare(&doc, path, layout_arg, auto_rotate, false)?;
    let vp = SvgViewport::from_rendered(rendered_bbox, rendered_width, rendered_height, prepared.ucs_deg);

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
        shx_dir: None,
        layer_filter: None,
    };
    let ir = build_rich_scene_ir_prepared(&doc, path, &prepared, &opts);

    let mut measurer = LabelMeasurer {
        vp: &vp,
        shx_registry: cached_shx_registry(None),
        font: load_font(None),
        glyph_metrics_cache: HashMap::with_capacity(256),
    };

    struct PendingGroup {
        text: String,
        etype: &'static str,
        layer: String,
        handle: Option<String>,
        anchor_world: [f64; 2],
        height_world: f64,
        clip_id: Option<u32>,
        box_acc: (f64, f64, f64, f64),
    }

    let mut raw_items: Vec<PixelLabelItem> = Vec::with_capacity(ir.primitives.len());
    let mut active_group: Option<(u32, PendingGroup)> = None;

    let flush_group = |pending: Option<(u32, PendingGroup)>,
                       measurer: &LabelMeasurer<'_>,
                       clips: &[ClipRegion],
                       out: &mut Vec<PixelLabelItem>| {
        if let Some((_, g)) = pending {
            if g.box_acc.0.is_finite() && g.box_acc.1.is_finite() {
                let clip_rect = measurer.vp.clip_rect_for(clips, g.clip_id);
                if let Some(item) = measurer.build_item(
                    g.text,
                    g.etype,
                    g.layer,
                    g.handle,
                    g.anchor_world,
                    g.box_acc,
                    g.height_world,
                    clip_rect,
                ) {
                    out.push(item);
                }
            }
        }
    };

    for prim in &ir.primitives {
        let RichPrimitive::PositionedText(pt_data) = prim else {
            continue;
        };
        let crate::rich_ir::PositionedTextData {
            text,
            anchor_world,
            height_world,
            width_factor,
            rotation_rad,
            align_x,
            align_y,
            primary_font,
            big_font,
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

        if active_group.as_ref().map(|(gid, _)| *gid) != *label_group {
            flush_group(active_group.take(), &measurer, &ir.clips, &mut raw_items);
        }

        let Some(sb) = measurer.measure_line_screen_bbox(
            primary_font,
            big_font,
            text,
            anchor_world[0],
            anchor_world[1],
            *height_world,
            *rotation_rad,
            *width_factor,
            *align_x,
            *align_y,
        ) else {
            continue;
        };

        let layer = ir
            .styles
            .get(*style)
            .map(|s| s.layer_name.clone())
            .unwrap_or_default();

        if let Some(gid) = *label_group {
            if let Some((_, ref mut g)) = active_group {
                g.box_acc.0 = g.box_acc.0.min(sb.0);
                g.box_acc.1 = g.box_acc.1.min(sb.1);
                g.box_acc.2 = g.box_acc.2.max(sb.2);
                g.box_acc.3 = g.box_acc.3.max(sb.3);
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
                    },
                ));
            }
        } else {
            let clip_rect = vp.clip_rect_for(&ir.clips, *clip_id);
            if let Some(item) = measurer.build_item(
                text.clone(),
                etype,
                layer,
                handle.clone(),
                *anchor_world,
                sb,
                *height_world,
                clip_rect,
            ) {
                raw_items.push(item);
            }
        }
    }
    flush_group(active_group.take(), &measurer, &ir.clips, &mut raw_items);

    // Deduplicate identical overlapping labels (within 0.5 px)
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
        let rw = (rendered_width as f64).max(1.0);
        let rh = (rendered_height as f64).max(1.0);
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
            let half_w_px = (st.text.len() as f64) * h_px * 0.35;
            let (px, py) = vp.to_px(st.cx, st.cy);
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
// 2. Pure-Rust Vector SVG Exporter (consumes `RichSceneIR`)
// ---------------------------------------------------------------------------

struct SvgEmitter<'a> {
    ir: &'a RichSceneIR,
    vp: &'a SvgViewport,
    lut: &'a PaletteLut,
    base_stroke_w: f32,
    subpixel_cull: bool,
    mega_guard: bool,
    defs_buf: String,
    clip_seq: usize,
    clip_ids: Vec<Option<String>>,
    layer_order: Vec<String>,
    layer_bufs: HashMap<String, String>,
    /// Painter's-order-preserving open stroke batch per layer: `(style_attrs, path_d)`.
    open_strokes: HashMap<String, (String, String)>,
    elements_written: usize,
    text_elements: usize,
}

impl<'a> SvgEmitter<'a> {
    fn new(
        ir: &'a RichSceneIR,
        vp: &'a SvgViewport,
        lut: &'a PaletteLut,
        subpixel_cull: bool,
        mega_guard: bool,
    ) -> Self {
        let mut defs_buf = String::new();
        let mut clip_ids = Vec::with_capacity(ir.clips.len());
        for (idx, reg) in ir.clips.iter().enumerate() {
            if reg.polygon_world.len() < 3 {
                clip_ids.push(None);
                continue;
            }
            let cid = format!("ir_clip_{idx}");
            let parent_attr = reg
                .parent_clip
                .and_then(|pid| clip_ids.get(pid as usize).and_then(|o| o.as_deref()))
                .map(|p| format!(" clip-path=\"url(#{p})\""))
                .unwrap_or_default();
            let mut d = String::new();
            for (i, pt) in reg.polygon_world.iter().enumerate() {
                let (px, py) = vp.to_px(pt[0], pt[1]);
                if !px.is_finite() || !py.is_finite() {
                    continue;
                }
                if i == 0 {
                    let _ = write!(d, "M{} {}", fmt_coord(px), fmt_coord(py));
                } else {
                    let _ = write!(d, " L{} {}", fmt_coord(px), fmt_coord(py));
                }
            }
            if !d.is_empty() {
                d.push('Z');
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
                clip_ids.push(Some(cid));
            } else {
                clip_ids.push(None);
            }
        }

        Self {
            ir,
            vp,
            lut,
            base_stroke_w: 0.95,
            subpixel_cull,
            mega_guard,
            defs_buf,
            clip_seq: 0,
            clip_ids,
            layer_order: Vec::new(),
            layer_bufs: HashMap::new(),
            open_strokes: HashMap::new(),
            elements_written: 0,
            text_elements: 0,
        }
    }

    fn ensure_layer_key(&mut self, layer: &str) -> String {
        let key = if layer.is_empty() { "0" } else { layer };
        if !self.layer_bufs.contains_key(key) {
            self.layer_order.push(key.to_string());
            self.layer_bufs.insert(key.to_string(), String::with_capacity(256));
        }
        key.to_string()
    }

    fn flush_open_stroke(&mut self, key: &str) {
        if let Some((attrs, d)) = self.open_strokes.remove(key) {
            if !d.is_empty() {
                if let Some(buf) = self.layer_bufs.get_mut(key) {
                    let _ = writeln!(buf, "  <path d=\"{d}\"{attrs}/>");
                }
            }
        }
    }

    fn flush_all_open_strokes(&mut self) {
        let keys: Vec<String> = self.open_strokes.keys().cloned().collect();
        for k in keys {
            self.flush_open_stroke(&k);
        }
    }

    fn push_stroked_subpath(&mut self, layer: &str, style_attrs: String, subpath_d: &str) {
        if subpath_d.is_empty() {
            return;
        }
        let key = self.ensure_layer_key(layer);
        let can_append = self
            .open_strokes
            .get(&key)
            .is_some_and(|(cur_attrs, cur_d)| cur_attrs == &style_attrs && cur_d.len() < 32_768);
        if can_append {
            if let Some((_, cur_d)) = self.open_strokes.get_mut(&key) {
                cur_d.push_str(subpath_d);
            }
        } else {
            self.flush_open_stroke(&key);
            self.open_strokes
                .insert(key, (style_attrs, subpath_d.to_string()));
        }
    }

    fn layer_buf_mut(&mut self, layer: &str) -> &mut String {
        let key = self.ensure_layer_key(layer);
        self.flush_open_stroke(&key);
        self.layer_bufs.entry(key).or_default()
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
        resolve_linetype_dash_vector(
            &self.ir.linetypes,
            style.linetype_name.as_str(),
            style.world_lt_scale(),
            self.vp.scale,
            1.0,
            0.0,
            self.ir.paper_space_linetype_scaling,
            self.ir.measurement_metric,
            1.0,
        )
    }

    fn clip_attr(&self, clip_id: Option<u32>, override_clip: Option<&str>) -> String {
        if let Some(cid) = override_clip {
            return format!(" clip-path=\"url(#{cid})\"");
        }
        clip_id
            .and_then(|id| self.clip_ids.get(id as usize).and_then(|o| o.as_deref()))
            .map(|cid| format!(" clip-path=\"url(#{cid})\""))
            .unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_polyline(
        &mut self,
        layer: &str,
        pts: &[[f64; 2]],
        closed: bool,
        rgb: (u8, u8, u8),
        lw_mul: f32,
        dash: Option<&[f32]>,
        alpha_u8: u8,
        clip_id: Option<u32>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let clip_rect = self.vp.clip_rect();
        let raw_pts: Vec<(f64, f64)> = pts
            .iter()
            .map(|p| self.vp.to_px_f64(p[0], p[1]))
            .filter(|&(x, y)| x.is_finite() && y.is_finite())
            .collect();
        let (runs, keep_closed) = crate::render::clip_polyline_f64(&raw_pts, closed, clip_rect);
        if runs.is_empty() {
            return;
        }
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        let hex = fmt_hex(rgb);
        let sw = (self.base_stroke_w * lw_mul).max(0.45);
        let dash_attr = Self::fmt_dash_attr(dash);
        let op_attr = if alpha_u8 < 255 {
            format!(" stroke-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
        } else {
            String::new()
        };
        let clip_attr = self.clip_attr(clip_id, None);
        let style_attrs = format!(
            " stroke=\"{hex}\" stroke-width=\"{}\"{dash_attr}{op_attr}{clip_attr}",
            fmt_coord(sw as f64)
        );
        let mut any_emitted = false;
        let mut run_d = String::new();
        for run in runs {
            let mut px_pts: Vec<(f64, f64)> = Vec::with_capacity(run.len());
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let dedup_dist = if self.mega_guard { 0.25 } else { 0.05 };
            for (px, py) in run {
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
                continue;
            }
            if (self.mega_guard || self.subpixel_cull)
                && (max_x - min_x) < 0.25
                && (max_y - min_y) < 0.25
            {
                continue;
            }
            if max_x < -32.0 || min_x > wf + 32.0 || max_y < -32.0 || min_y > hf + 32.0 {
                continue;
            }
            if push_compact_svg_subpath(&mut run_d, &px_pts, keep_closed) {
                any_emitted = true;
            }
        }
        if any_emitted {
            self.push_stroked_subpath(layer, style_attrs, &run_d);
            self.elements_written += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_segments(
        &mut self,
        layer: &str,
        segments: &[([f64; 2], [f64; 2])],
        hatch_clip: Option<&(Vec<Vec<[f64; 2]>>, RichFillRule)>,
        rgb: (u8, u8, u8),
        lw_mul: f32,
        dash: Option<&[f32]>,
        alpha_u8: u8,
        clip_id: Option<u32>,
    ) {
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

    #[allow(clippy::too_many_arguments)]
    fn emit_filled_contours(
        &mut self,
        layer: &str,
        contours: &[Vec<[f64; 2]>],
        rgb: (u8, u8, u8),
        alpha_u8: u8,
        fill_rule: RichFillRule,
        clip_id: Option<u32>,
    ) {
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
            for (px, py) in clipped {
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
        let hex = fmt_hex(rgb);
        let rule = if fill_rule == RichFillRule::EvenOdd {
            " fill-rule=\"evenodd\""
        } else {
            ""
        };
        let op_attr = if alpha_u8 < 255 {
            format!(" fill-opacity=\"{:.2}\"", (alpha_u8 as f32) / 255.0)
        } else {
            String::new()
        };
        let clip_attr = self.clip_attr(clip_id, None);
        let elem = format!(
            "  <path d=\"{}\" fill=\"{hex}\" stroke=\"none\"{rule}{op_attr}{clip_attr}/>\n",
            d.trim_end()
        );
        self.layer_buf_mut(layer).push_str(&elem);
        self.elements_written += 1;
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_text(
        &mut self,
        layer: &str,
        etype: &str,
        text: &str,
        anchor_world: [f64; 2],
        height_world: f64,
        rot_rad: f64,
        align_x: f32,
        align_y: f32,
        underlined: bool,
        rgb: (u8, u8, u8),
        clip_id: Option<u32>,
    ) {
        if text.is_empty() {
            return;
        }
        let px_h = height_world.abs() * self.vp.scale * 1.28;
        if etype == "LINETYPE" && px_h < 1.5 {
            return;
        }
        if px_h < 0.35 && (self.mega_guard || self.subpixel_cull) {
            return;
        }
        let px_h = px_h.clamp(1.5, 220.0);
        let (bx, by) = self.vp.to_px(anchor_world[0], anchor_world[1]);
        if !bx.is_finite() || !by.is_finite() {
            return;
        }
        let wf = self.vp.width as f64;
        let hf = self.vp.height as f64;
        if bx < -500.0 || bx > wf + 500.0 || by < -250.0 || by > hf + 250.0 {
            return;
        }
        let eff_rot_deg = -(rot_rad - self.vp.ucs_rad()).to_degrees();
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
        let space_attr = if expanded_text.contains("  ") {
            " xml:space=\"preserve\""
        } else {
            ""
        };
        let clip_attr = self.clip_attr(clip_id, None);
        let elem = format!(
            "  <text x=\"{}\" y=\"{}\" font-size=\"{:.2}\" fill=\"{hex}\" stroke=\"none\" text-anchor=\"{anchor}\" font-family=\"Noto Sans CJK SC, sans-serif\"{space_attr}{tf_attr}{dec_attr}{clip_attr}>{}</text>\n",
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
                    let eff_lw = if *constant_width_world > 1e-6 {
                        let cw_px = (*constant_width_world * self.vp.scale) as f32;
                        (cw_px / self.base_stroke_w.max(0.2)).clamp(base_lw * *width_mul, 6.0)
                    } else {
                        base_lw * *width_mul
                    };
                    let dash = self.resolve_dash(style, *force_solid, *explicit_dash_px);
                    self.emit_polyline(
                        layer,
                        pts,
                        *closed,
                        rgb,
                        eff_lw,
                        dash.as_deref(),
                        style.alpha,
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
                    let r_px = radius.abs() * self.vp.scale;
                    if (self.subpixel_cull || self.mega_guard) && r_px < 0.25 {
                        continue;
                    }
                    let (cx, cy) = self.vp.to_px(center[0], center[1]);
                    if !cx.is_finite() || !cy.is_finite() || !r_px.is_finite() {
                        continue;
                    }
                    let wf = self.vp.width as f64;
                    let hf = self.vp.height as f64;
                    if cx + r_px < -32.0 || cx - r_px > wf + 32.0 || cy + r_px < -32.0 || cy - r_px > hf + 32.0 {
                        continue;
                    }
                    let rgb = self.lut.resolve_resolved(style.color);
                    let hex = fmt_hex(rgb);
                    let sw = (self.base_stroke_w * base_lw * *width_mul).max(0.45);
                    let dash = self.resolve_dash(style, *force_solid, None);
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
                        rgb,
                        base_lw * *width_mul,
                        dash.as_deref(),
                        style.alpha,
                        *clip_id,
                    );
                }
                RichPrimitive::FilledContours {
                    contours,
                    fill_rule,
                    use_fill_palette,
                    alpha_override,
                    clip_id,
                    ..
                } => {
                    let rgb = if *use_fill_palette {
                        self.lut.resolve_fill_resolved(style.color)
                    } else {
                        self.lut.resolve_resolved(style.color)
                    };
                    let alpha = alpha_override.unwrap_or(style.alpha);
                    self.emit_filled_contours(layer, contours, rgb, alpha, *fill_rule, *clip_id);
                }
                RichPrimitive::WipeoutMask {
                    polygon, clip_id, ..
                } => {
                    self.emit_filled_contours(
                        layer,
                        std::slice::from_ref(polygon),
                        bg_rgb,
                        255,
                        RichFillRule::EvenOdd,
                        *clip_id,
                    );
                }
                RichPrimitive::PointMarker { pos, clip_id, .. } => {
                    let rgb = self.lut.resolve_resolved(style.color);
                    let d = 1.6 / self.vp.scale.max(1e-9);
                    self.emit_polyline(
                        layer,
                        &[[pos[0] - d, pos[1]], [pos[0] + d, pos[1]]],
                        false,
                        rgb,
                        0.75,
                        None,
                        style.alpha,
                        *clip_id,
                    );
                    self.emit_polyline(
                        layer,
                        &[[pos[0], pos[1] - d], [pos[0], pos[1] + d]],
                        false,
                        rgb,
                        0.75,
                        None,
                        style.alpha,
                        *clip_id,
                    );
                }
                RichPrimitive::PositionedText(pt_data) => {
                    let crate::rich_ir::PositionedTextData {
                        text,
                        anchor_world,
                        height_world,
                        rotation_rad,
                        align_x,
                        align_y,
                        underlined,
                        etype,
                        clip_id,
                        ..
                    } = pt_data.as_ref();
                    let rgb = self.lut.resolve_resolved(style.color);
                    self.emit_text(
                        layer,
                        etype,
                        text,
                        *anchor_world,
                        *height_world,
                        *rotation_rad,
                        *align_x,
                        *align_y,
                        *underlined,
                        rgb,
                        *clip_id,
                    );
                }
                RichPrimitive::RasterQuad(_) => {}
            }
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
    export_svg_with_layers(
        path_str,
        out_svg_path,
        layout_arg,
        auto_rotate,
        theme,
        bbox_override,
        max_px,
        ctb_path,
        None,
    )
}

/// Export a CAD drawing (or cropped region) as a layer-grouped vector SVG with optional layer filter.
#[allow(clippy::too_many_arguments)]
pub fn export_svg_with_layers(
    path_str: &str,
    out_svg_path: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    bbox_override: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    ctb_path: Option<&str>,
    layers: Option<&[String]>,
) -> Result<SvgExportOutcome, String> {
    if let Some(b) = bbox_override {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err("InvalidBBox: bbox coordinates must be finite numbers".to_string());
        }
    }
    let path = Path::new(path_str);
    let (doc, probe, _doc_hit) = load_cached_doc(path)?;
    let mut degraded_reasons: Vec<String> = Vec::new();
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    crate::append_doc_degraded_reasons(&mut degraded_reasons, &probe, &xref_status);
    let prepared = PreparedLayout::prepare(&doc, path, layout_arg, auto_rotate, bbox_override.is_none())?;
    let scene_bbox = if let Some(b) = bbox_override {
        (b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3))
    } else {
        prepared.smart_bbox.unwrap_or((0.0, 0.0, 100.0, 100.0))
    };
    let target_bbox = prepared.framed_bbox(bbox_override);

    let theme_mode = ThemeMode::parse(theme);
    let ctb_map = ctb_path
        .map(|cp| parse_ctb_file(Path::new(cp)))
        .filter(|m| !m.is_empty());
    let vp = SvgViewport::new(target_bbox, max_px, prepared.ucs_deg);
    let lut = PaletteLut::new_with_ctb(theme_mode, ctb_map.as_ref());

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
        cull_bbox: Some([target_bbox.0, target_bbox.1, target_bbox.2, target_bbox.3]),
        view_span_world: ((vp.width.max(vp.height) as f64) / vp.scale.max(1e-9)) * 2.0,
        allow_subpixel_cull: true,
        allow_mega_guard: true,
        text_only: false,
        expand_complex_linetypes: true,
        generate_hatch_patterns: true,
        decode_rasters: false,
        shx_dir: None,
        layer_filter,
    };
    let ir = build_rich_scene_ir_prepared(&doc, path, &prepared, &opts);

    let mut emitter = SvgEmitter::new(
        &ir,
        &vp,
        &lut,
        prepared.visible_entities > 60_000,
        prepared.visible_entities > 250_000,
    );
    emitter.emit_all();
    emitter.flush_all_open_strokes();

    let bg_hex = if theme_mode == ThemeMode::Dark {
        "#000000"
    } else {
        "#ffffff"
    };
    let out_path = Path::new(out_svg_path);
    ensure_parent_dir(out_path)?;
    // Stream layer buffers via a same-directory temp file + atomic rename so mid-write
    // ENOSPC/I/O failures never leave a truncated `.svg` at `out_path`.
    let byte_len: usize = {
        use std::io::{BufWriter, Write as IoWrite};
        let parent_dir = out_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp_file = tempfile::NamedTempFile::new_in(parent_dir)
            .map_err(|e| format!("Failed to create temp SVG in {}: {e}", parent_dir.display()))?;
        let mut w = BufWriter::with_capacity(64 * 1024, tmp_file.as_file());
        let mut total_bytes = 0usize;
        let mut write_chunk = |s: &str| -> Result<(), String> {
            w.write_all(s.as_bytes())
                .map_err(|e| format!("Failed to write SVG {}: {e}", out_path.display()))?;
            total_bytes += s.len();
            Ok(())
        };
        write_chunk("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n")?;
        let header = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {} {}\" width=\"{}\" height=\"{}\">\n",
            vp.width, vp.height, vp.width, vp.height
        );
        write_chunk(&header)?;
        if !emitter.defs_buf.is_empty() {
            write_chunk("<defs>\n")?;
            write_chunk(&emitter.defs_buf)?;
            write_chunk("</defs>\n")?;
        }
        let bg_rect = format!(
            "<rect width=\"{}\" height=\"{}\" fill=\"{bg_hex}\"/>\n",
            vp.width, vp.height
        );
        write_chunk(&bg_rect)?;
        for layer_name in &emitter.layer_order {
            if let Some(body) = emitter.layer_bufs.get(layer_name) {
                if body.is_empty() {
                    continue;
                }
                let open_g = format!(
                    "<g data-layer=\"{}\" fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n",
                    escape_xml(layer_name)
                );
                write_chunk(&open_g)?;
                write_chunk(body)?;
                write_chunk("</g>\n")?;
            }
        }
        write_chunk("</svg>\n")?;
        w.flush()
            .map_err(|e| format!("Failed to flush SVG {}: {e}", out_path.display()))?;
        drop(w);
        tmp_file
            .persist(out_path)
            .map_err(|e| format!("Failed to finalize SVG {}: {}", out_path.display(), e.error))?;
        total_bytes
    };

    let degraded = !degraded_reasons.is_empty();
    Ok(SvgExportOutcome {
        ok: true,
        out_path: out_svg_path.to_string(),
        layout: ir.active_layout.clone(),
        width: vp.width,
        height: vp.height,
        size_kb: ((byte_len as f64 / 1024.0) * 100.0).round() / 100.0,
        elements_written: emitter.elements_written,
        text_elements: emitter.text_elements,
        bbox: crate::round_bbox4_like_inspect([
            scene_bbox.0,
            scene_bbox.1,
            scene_bbox.2,
            scene_bbox.3,
        ]),
        degraded,
        degraded_reasons,
    })
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{render_file_ex, wrap_mtext_lines};
    use acadrust::entities::mtext::AttachmentPoint;
    use acadrust::entities::{Circle, Insert, Line, MText, Text};
    use acadrust::tables::BlockRecord;
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};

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

        let vp = SvgViewport::new(crop_box, 800, 0.0);
        assert_eq!(vp.width, render_out.width);
        assert_eq!(vp.height, render_out.height);
        let (expected_px, expected_py) = vp.to_px(50.0, 40.0);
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
        assert!(svg.contains(
            "<g data-layer=\"WALLS\" fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\">"
        ));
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

        let mut t_cjk = Text::default();
        t_cjk.value = "污水处理系统布置及规模一览表".to_string();
        t_cjk.insertion_point = Vector3::new(20.0, 150.0, 0.0);
        t_cjk.height = 10.0;
        t_cjk.width_factor = 0.70;
        doc.add_entity(EntityType::Text(t_cjk)).unwrap();

        let mut t_tiny = Text::default();
        t_tiny.value = "W10".to_string();
        t_tiny.insertion_point = Vector3::new(20.0, 110.0, 0.0);
        t_tiny.height = 0.7;
        t_tiny.width_factor = 0.85;
        doc.add_entity(EntityType::Text(t_tiny)).unwrap();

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
