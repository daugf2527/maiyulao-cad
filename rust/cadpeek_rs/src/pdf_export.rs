//! Pure-Rust Vector PDF exporter powered by `krilla 0.8` + unified `RichSceneIR`.
//!
//! Exports CAD drawings directly from the single lossless `RichSceneIR` frontend to crisp
//! vector PDFs with zero Python / PyMuPDF / ODA / Cairo dependencies:
//! - Exact `SORTENTSTABLE` draw order, XREF, nested XCLIP & non-rectangular PaperSpace `VPCLIP`
//! - True vector strokes, arcs, splines, dashed/center/phantom & complex text/shape linetypes
//! - EvenOdd/Winding solid hatches & clipped vector hatch patterns + embedded `RasterImage`s
//! - Automatic CJK OpenType/TTC font subsetting + `ToUnicode` CMap (searchable Chinese text)
//! - Multi-page `--layout all` & multi-frame batch PDF export with PDF Outline bookmarks
//! - Optional `.ctb` plot-style color & lineweight overrides + CAD coordinate ruler

use crate::ctb::{parse_ctb_file, CtbMap};
use crate::lazy_font::LazyFont;
use crate::render::{
    font_cache_key, load_cached_doc, load_font_with_source, merge_missing_glyphs,
    resolve_linetype_dash_vector, scan_ir_missing_glyphs, scalloped_revcloud_pts,
    MissingGlyphsReport, PaletteLut, ThemeMode,
};
use crate::rich_ir::{
    build_rich_scene_ir_prepared, ClipRegion, PreparedLayout, RichBuildOptions, RichFillRule,
    RichPrimitive, RichSceneIR, StyleEntry,
};
use crate::{
    build_layer_states, collect_layouts, entity_is_visible, layout_entities,
    resolve_active_layout, rot_xy,
};
use acadrust::CadDocument;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use krilla::color::rgb;
use krilla::destination::XyzDestination;
use krilla::geom::{PathBuilder, Point, Rect, Size, Transform};
use krilla::image::Image as KrillaImage;
use krilla::num::NormalizedF32;
use krilla::outline::{Outline, OutlineNode};
use krilla::page::PageSettings;
use krilla::paint::{
    Fill, FillRule, LineCap, LineJoin, LinearGradient, Pattern, SpreadMethod, Stop, Stroke,
    StrokeDash,
};
use krilla::surface::Surface;
use krilla::text::{Font as KrillaFont, TextDirection};
use krilla::graphic::Graphic;
use krilla::Document;
use serde::Serialize;
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

const MAX_KRILLA_FONT_CACHE_ENTRIES: usize = 4;

static KRILLA_FONT_CACHE: OnceLock<Mutex<Vec<(String, KrillaFont)>>> = OnceLock::new();

fn lock_krilla_cache(m: &Mutex<Vec<(String, KrillaFont)>>) -> std::sync::MutexGuard<'_, Vec<(String, KrillaFont)>> {
    m.lock().unwrap_or_else(|e| {
        let mut g = e.into_inner();
        g.clear();
        g
    })
}

pub fn clear_krilla_font_cache() {
    let dropped = if let Some(m) = KRILLA_FONT_CACHE.get() {
        let mut g = lock_krilla_cache(m);
        std::mem::take(&mut *g)
    } else {
        Vec::new()
    };
    drop(dropped);
}

pub(crate) fn load_krilla_font(custom_path: Option<&str>) -> Option<KrillaFont> {
    let key = font_cache_key(custom_path);
    let cache = KRILLA_FONT_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let mut g = lock_krilla_cache(cache);
        if let Some(pos) = g.iter().position(|(k, _)| k == &key) {
            let entry = g.remove(pos);
            let out = entry.1.clone();
            g.push(entry);
            return Some(out);
        }
    }
    // Reuse the zero-copy `krilla::Data` (`Arc<[u8]>`) already cached in `LazyFont` so raw
    // CJK `.ttc` bytes are read and stored at most once across PNG/tiles/SVG/PDF pipelines.
    let (lazy_font, _) = load_font_with_source(custom_path)?;
    let shared = lazy_font.krilla_data();
    let idx = lazy_font.face_index();
    let font = KrillaFont::new(shared.clone(), idx).or_else(|| KrillaFont::new(shared, 0))?;
    let evicted = {
        let mut g = lock_krilla_cache(cache);
        let mut ev = Vec::new();
        if let Some(pos) = g.iter().position(|(k, _)| k == &key) {
            ev.push(g.remove(pos));
        }
        while g.len() >= MAX_KRILLA_FONT_CACHE_ENTRIES {
            ev.push(g.remove(0));
        }
        g.push((key, font.clone()));
        ev
    };
    drop(evicted);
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_glyphs: Option<MissingGlyphsReport>,
}

#[derive(Serialize, Clone)]
pub struct PdfExportOutcome {
    pub ok: bool,
    pub out_path: String,
    pub pages: Vec<PdfPageInfo>,
    pub total_pages: usize,
    pub size_kb: f64,
    pub doc_cache_hit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_glyphs: Option<MissingGlyphsReport>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
}

#[derive(Clone, Copy)]
struct PdfViewport {
    xmin: f64,
    ymin: f64,
    scale: f64,
    pad: f64,
    width_pt: f32,
    height_pt: f32,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
}

impl PdfViewport {
    fn from_bbox(bbox: (f64, f64, f64, f64), ucs_deg: f64) -> Self {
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
        let used_w = dx * scale;
        let used_h = dy * scale;
        let eff_pad_x = (page_w as f64 - used_w) * 0.5;
        let eff_pad_y = (page_h as f64 - used_h) * 0.5;
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        Self {
            xmin: bbox.0 - (eff_pad_x - pad) / scale,
            ymin: bbox.1 - (eff_pad_y - pad) / scale,
            scale,
            pad,
            width_pt: page_w,
            height_pt: page_h,
            do_rot,
            cos_a: rad.cos(),
            sin_a: rad.sin(),
        }
    }

    #[inline]
    fn world_to_pt_f64(&self, wx: f64, wy: f64) -> (f64, f64) {
        let (rx, ry) = if self.do_rot {
            rot_xy(wx, wy, self.cos_a, self.sin_a)
        } else {
            (wx, wy)
        };
        let px = self.pad + (rx - self.xmin) * self.scale;
        let py = (self.height_pt as f64) - self.pad - (ry - self.ymin) * self.scale;
        (px, py)
    }

    #[inline]
    fn clip_rect(&self) -> [f64; 4] {
        [
            -256.0,
            -256.0,
            self.width_pt as f64 + 256.0,
            self.height_pt as f64 + 256.0,
        ]
    }

    #[inline]
    fn world_to_pt(&self, wx: f64, wy: f64) -> (f32, f32) {
        let (px, py) = self.world_to_pt_f64(wx, wy);
        (px.clamp(-5000.0, 15000.0) as f32, py.clamp(-5000.0, 15000.0) as f32)
    }

    fn build_clip_path(&self, reg: &ClipRegion) -> Option<(krilla::geom::Path, FillRule)> {
        if reg.polygon_world.len() < 3 {
            return None;
        }
        let raw: Vec<(f64, f64)> = reg
            .polygon_world
            .iter()
            .map(|pt| self.world_to_pt_f64(pt[0], pt[1]))
            .collect();
        let clipped = crate::render::clip_polygon_f64(&raw, self.clip_rect());
        if clipped.len() < 3 {
            if reg.inverted {
                // Hole outside page -> no clipping needed.
                return None;
            }
            // Positive clip completely outside page -> emit degenerate empty clip rect off-canvas.
            let mut pb = PathBuilder::new();
            pb.move_to(-10.0, -10.0);
            pb.line_to(-9.0, -10.0);
            pb.line_to(-9.0, -9.0);
            pb.close();
            return pb.finish().map(|p| (p, FillRule::NonZero));
        }
        let mut pb = PathBuilder::new();
        if reg.inverted {
            let [x0, y0, x1, y1] = self.clip_rect();
            pb.move_to(x0 as f32, y0 as f32);
            pb.line_to(x1 as f32, y0 as f32);
            pb.line_to(x1 as f32, y1 as f32);
            pb.line_to(x0 as f32, y1 as f32);
            pb.close();
        }
        pb.move_to(clipped[0].0 as f32, clipped[0].1 as f32);
        for &(px, py) in &clipped[1..] {
            pb.line_to(px as f32, py as f32);
        }
        pb.close();
        let rule = if reg.inverted {
            FillRule::EvenOdd
        } else {
            FillRule::NonZero
        };
        pb.finish().map(|p| (p, rule))
    }
}

/// Quantized Form XObject cache key for repeated vector symbols (`Circle` & `PointMarker`)
/// emitted via `krilla::Graphic` so identical symbols are serialized ONCE in the PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PdfGraphicKey {
    /// Solid circle centered at origin: `(radius_hundredths_pt, rgb, lw_hundredths_pt, alpha_u8)`
    SolidCircle(u32, (u8, u8, u8), u16, u8),
    /// Point crosshair marker centered at origin: `(rgb, alpha_u8)`
    PointCross((u8, u8, u8), u8),
}

struct PdfEmitter<'a, 'b> {
    ir: &'a RichSceneIR,
    lut: &'a PaletteLut,
    vp: PdfViewport,
    surface: &'b mut Surface<'a>,
    font: Option<KrillaFont>,
    font_metrics: Option<&'a LazyFont>,
    base_lw: f32,
    clip_paths: Vec<Option<(krilla::geom::Path, FillRule)>>,
    /// Pre-counted primitive occurrence frequencies (mitigates krilla #496:
    /// `ZlibEncoder::new` allocates 300KB per Form XObject stream, so we ONLY
    /// promote symbols occurring >= 3 times into a shared `krilla::Graphic`).
    graphic_freq: HashMap<PdfGraphicKey, usize>,
    graphic_cache: HashMap<PdfGraphicKey, Graphic>,
    drawn: usize,
    text_drawn: usize,
    layer_names: &'b mut Vec<String>,
    layer_map: &'b mut HashMap<String, usize>,
    current_ocg: Option<usize>,
}

impl<'a, 'b> PdfEmitter<'a, 'b> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        ir: &'a RichSceneIR,
        lut: &'a PaletteLut,
        vp: PdfViewport,
        surface: &'b mut Surface<'a>,
        font: Option<KrillaFont>,
        font_metrics: Option<&'a LazyFont>,
        base_lw: f32,
        layer_names: &'b mut Vec<String>,
        layer_map: &'b mut HashMap<String, usize>,
    ) -> Self {
        let clip_paths = ir
            .clips
            .iter()
            .map(|reg| vp.build_clip_path(reg))
            .collect();
        let mut graphic_freq: HashMap<PdfGraphicKey, usize> = HashMap::new();
        let cr = vp.clip_rect();
        for prim in &ir.primitives {
            let Some(style) = ir.styles.get(prim.style_id()) else {
                continue;
            };
            let base_lw_mul = lut.effective_lw_mul(style);
            let alpha_u8 = style.alpha;
            match prim {
                RichPrimitive::Circle {
                    center,
                    radius,
                    width_mul,
                    force_solid,
                    ..
                } => {
                    let r_pt = radius.abs() * vp.scale;
                    if r_pt >= 0.12 {
                        let rgb_col = lut.resolve_resolved(style.color);
                        let w = (base_lw * base_lw_mul * *width_mul).max(0.15);
                        let (cx_f64, cy_f64) = vp.world_to_pt_f64(center[0], center[1]);
                        let is_solid = *force_solid
                            || resolve_linetype_dash_vector(
                                &ir.linetypes,
                                style.linetype_name.as_str(),
                                style.world_lt_scale(),
                                vp.scale,
                                w,
                                TAU * r_pt,
                                ir.paper_space_linetype_scaling,
                                ir.measurement_metric,
                                0.68,
                            )
                            .is_none();
                        if is_solid
                            && cx_f64 - r_pt >= cr[0]
                            && cx_f64 + r_pt <= cr[2]
                            && cy_f64 - r_pt >= cr[1]
                            && cy_f64 + r_pt <= cr[3]
                        {
                            let key = PdfGraphicKey::SolidCircle(
                                (r_pt * 100.0).round().clamp(1.0, u32::MAX as f64) as u32,
                                rgb_col,
                                (w * 100.0).round().clamp(1.0, u16::MAX as f32) as u16,
                                alpha_u8,
                            );
                            *graphic_freq.entry(key).or_insert(0) += 1;
                        }
                    }
                }
                RichPrimitive::PointMarker { .. } => {
                    let rgb_col = lut.resolve_resolved(style.color);
                    let key = PdfGraphicKey::PointCross(rgb_col, alpha_u8);
                    *graphic_freq.entry(key).or_insert(0) += 1;
                }
                _ => {}
            }
        }
        Self {
            ir,
            lut,
            vp,
            surface,
            font,
            font_metrics,
            base_lw,
            clip_paths,
            graphic_freq,
            graphic_cache: HashMap::new(),
            drawn: 0,
            text_drawn: 0,
            layer_names,
            layer_map,
            current_ocg: None,
        }
    }

    /// Build an exact 4-segment cubic Bézier circle path centered at `(cx, cy)` with radius `r`.
    /// Replaces 16-72 polyline chord approximations with smooth analytical PDF curves (`c` operator).
    fn build_bezier_circle_path(cx: f32, cy: f32, r: f32) -> Option<krilla::geom::Path> {
        const KAPPA: f32 = 0.552_284_8;
        let k = r * KAPPA;
        let mut pb = PathBuilder::new();
        pb.move_to(cx + r, cy);
        pb.cubic_to(cx + r, cy + k, cx + k, cy + r, cx, cy + r);
        pb.cubic_to(cx - k, cy + r, cx - r, cy + k, cx - r, cy);
        pb.cubic_to(cx - r, cy - k, cx - k, cy - r, cx, cy - r);
        pb.cubic_to(cx + k, cy - r, cx + r, cy - k, cx + r, cy);
        pb.close();
        pb.finish()
    }

    fn emit_cached_solid_circle(
        &mut self,
        cx: f32,
        cy: f32,
        r_pt: f64,
        rgb_col: (u8, u8, u8),
        w: f32,
        alpha_f: f32,
    ) {
        const MIN_FORM_XOBJECT_REUSE: usize = 3;
        let key = PdfGraphicKey::SolidCircle(
            (r_pt * 100.0).round().clamp(1.0, u32::MAX as f64) as u32,
            rgb_col,
            (w * 100.0).round().clamp(1.0, u16::MAX as f32) as u16,
            (alpha_f * 255.0).round().clamp(0.0, 255.0) as u8,
        );
        // Mitigate krilla #496: never allocate a 300KB ZlibEncoder Form XObject stream
        // for unique or rare circles (<3 occurrences); emit a compact 4-cubic-Bézier path inline.
        if self.graphic_freq.get(&key).copied().unwrap_or(0) < MIN_FORM_XOBJECT_REUSE {
            if let Some(path) = Self::build_bezier_circle_path(cx, cy, r_pt as f32) {
                self.stroke_path(&path, rgb_col, w, alpha_f, None);
            }
            return;
        }
        let graphic = if let Some(g) = self.graphic_cache.get(&key) {
            g.clone()
        } else {
            let Some(path) = Self::build_bezier_circle_path(0.0, 0.0, r_pt as f32) else {
                return;
            };
            let mut sb = self.surface.stream_builder();
            {
                let mut sub = sb.surface();
                sub.set_fill(None);
                sub.set_stroke(Some(Stroke {
                    paint: rgb::Color::new(rgb_col.0, rgb_col.1, rgb_col.2).into(),
                    width: w.max(0.15),
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    opacity: NormalizedF32::new(alpha_f.clamp(0.0, 1.0))
                        .unwrap_or(NormalizedF32::ONE),
                    dash: None,
                    ..Default::default()
                }));
                sub.draw_path(&path);
                sub.finish();
            }
            let g = Graphic::new(sb.finish(), false);
            if self.graphic_cache.len() < 4096 {
                self.graphic_cache.insert(key, g.clone());
            }
            g
        };
        self.surface
            .push_transform(&Transform::from_translate(cx, cy));
        self.surface.draw_graphic(graphic);
        self.surface.pop();
        self.drawn += 1;
    }

    fn emit_cached_point_marker(&mut self, cx: f32, cy: f32, rgb_col: (u8, u8, u8), alpha_f: f32) {
        const MIN_FORM_XOBJECT_REUSE: usize = 3;
        let key = PdfGraphicKey::PointCross(
            rgb_col,
            (alpha_f * 255.0).round().clamp(0.0, 255.0) as u8,
        );
        if self.graphic_freq.get(&key).copied().unwrap_or(0) < MIN_FORM_XOBJECT_REUSE {
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 1.2, cy);
            pb.line_to(cx + 1.2, cy);
            pb.move_to(cx, cy - 1.2);
            pb.line_to(cx, cy + 1.2);
            if let Some(path) = pb.finish() {
                self.stroke_path(&path, rgb_col, 0.35, alpha_f, None);
            }
            return;
        }
        let graphic = if let Some(g) = self.graphic_cache.get(&key) {
            g.clone()
        } else {
            let mut pb = PathBuilder::new();
            pb.move_to(-1.2, 0.0);
            pb.line_to(1.2, 0.0);
            pb.move_to(0.0, -1.2);
            pb.line_to(0.0, 1.2);
            let Some(path) = pb.finish() else {
                return;
            };
            let mut sb = self.surface.stream_builder();
            {
                let mut sub = sb.surface();
                sub.set_fill(None);
                sub.set_stroke(Some(Stroke {
                    paint: rgb::Color::new(rgb_col.0, rgb_col.1, rgb_col.2).into(),
                    width: 0.35,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    opacity: NormalizedF32::new(alpha_f.clamp(0.0, 1.0))
                        .unwrap_or(NormalizedF32::ONE),
                    dash: None,
                    ..Default::default()
                }));
                sub.draw_path(&path);
                sub.finish();
            }
            let g = Graphic::new(sb.finish(), false);
            if self.graphic_cache.len() < 4096 {
                self.graphic_cache.insert(key, g.clone());
            }
            g
        };
        self.surface
            .push_transform(&Transform::from_translate(cx, cy));
        self.surface.draw_graphic(graphic);
        self.surface.pop();
        self.drawn += 1;
    }

    fn emit_ocg_sentinel(&mut self, x1: f32) {
        let mut pb = PathBuilder::new();
        pb.move_to(-912_345.0, -912_345.0);
        pb.line_to(x1, -912_345.0);
        if let Some(p) = pb.finish() {
            self.surface.set_fill(None);
            self.surface.set_stroke(Some(Stroke {
                paint: rgb::Color::new(0, 0, 0).into(),
                width: 0.01,
                opacity: NormalizedF32::new(0.01).unwrap_or(NormalizedF32::ONE),
                ..Default::default()
            }));
            self.surface.draw_path(&p);
        }
    }

    fn switch_ocg_layer(&mut self, layer_name: &str) {
        const MAX_OCG_LAYERS: usize = 512;
        let clean = if layer_name.trim().is_empty() {
            "0"
        } else {
            layer_name.trim()
        };
        let idx = if let Some(&existing) = self.layer_map.get(clean) {
            existing
        } else if self.layer_names.len() < MAX_OCG_LAYERS {
            let new_idx = self.layer_names.len();
            self.layer_names.push(clean.to_string());
            self.layer_map.insert(clean.to_string(), new_idx);
            new_idx
        } else {
            self.close_ocg_layer();
            return;
        };
        if self.current_ocg != Some(idx) {
            self.current_ocg = Some(idx);
            self.emit_ocg_sentinel(-912_345.0 - (idx as f32) - 1.0);
        }
    }

    fn close_ocg_layer(&mut self) {
        if self.current_ocg.take().is_some() {
            self.emit_ocg_sentinel(-912_344.0);
        }
    }

    fn push_clip_chain(&mut self, clip_id: Option<u32>) -> usize {
        let mut chain = Vec::new();
        let mut cur = clip_id;
        let mut guard = 0usize;
        while let Some(id) = cur {
            if guard >= 16 {
                break;
            }
            guard += 1;
            chain.push(id);
            cur = self.ir.clips.get(id as usize).and_then(|c| c.parent_clip);
        }
        chain.reverse();
        let mut pushed = 0usize;
        for id in chain {
            if let Some(Some((ref path, rule))) = self.clip_paths.get(id as usize) {
                self.surface.push_clip_path(path, rule);
                pushed += 1;
            }
        }
        pushed
    }

    fn pop_clips(&mut self, count: usize) {
        for _ in 0..count {
            self.surface.pop();
        }
    }

    fn resolve_dash(
        &self,
        style: &StyleEntry,
        force_solid: bool,
        explicit_dash_px: Option<[f32; 2]>,
        stroke_width_pt: f32,
        path_len_pt: f64,
    ) -> Option<StrokeDash> {
        if let Some([a, b]) = explicit_dash_px {
            return Some(StrokeDash {
                array: vec![(a * 0.68).max(0.5), (b * 0.68).max(0.5)],
                offset: 0.0,
            });
        }
        if force_solid {
            return None;
        }
        let arr = resolve_linetype_dash_vector(
            &self.ir.linetypes,
            style.linetype_name.as_str(),
            style.world_lt_scale(),
            self.vp.scale,
            stroke_width_pt,
            path_len_pt,
            self.ir.paper_space_linetype_scaling,
            self.ir.measurement_metric,
            0.68,
        )?;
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
        rgb_col: (u8, u8, u8),
        width: f32,
        alpha: f32,
        dash: Option<StrokeDash>,
    ) {
        let cap = if dash.is_some() {
            LineCap::Butt
        } else {
            LineCap::Round
        };
        self.surface.set_fill(None);
        self.surface.set_stroke(Some(Stroke {
            paint: rgb::Color::new(rgb_col.0, rgb_col.1, rgb_col.2).into(),
            width: width.max(0.15),
            miter_limit: 4.0,
            line_cap: cap,
            line_join: LineJoin::Round,
            opacity: NormalizedF32::new(alpha.clamp(0.02, 1.0)).unwrap_or(NormalizedF32::ONE),
            dash,
        }));
        self.surface.draw_path(path);
        self.drawn += 1;
    }

    fn fill_path(&mut self, path: &krilla::geom::Path, rgb_col: (u8, u8, u8), alpha: f32, rule: FillRule) {
        self.surface.set_stroke(None);
        self.surface.set_fill(Some(Fill {
            paint: rgb::Color::new(rgb_col.0, rgb_col.1, rgb_col.2).into(),
            opacity: NormalizedF32::new(alpha.clamp(0.02, 1.0)).unwrap_or(NormalizedF32::ONE),
            rule,
        }));
        self.surface.draw_path(path);
        self.drawn += 1;
    }

    fn estimate_line_width_pt(&self, s: &str, font_pt: f32) -> f32 {
        let mut w = 0.0_f32;
        if let Some(fm) = self.font_metrics {
            for ch in crate::render::expand_single_line_tabs(s, 512) {
                let adv = fm.advance_width(ch, font_pt);
                if adv > 0.0 && adv.is_finite() {
                    w += adv;
                } else if ch.is_ascii() {
                    w += font_pt * 0.56;
                } else {
                    w += font_pt * 1.02;
                }
            }
            return w;
        }
        for ch in crate::render::expand_single_line_tabs(s, 512) {
            if ch == ' ' {
                w += font_pt * 0.56;
            } else if ch.is_ascii() {
                w += font_pt * 0.56;
            } else {
                w += font_pt * 1.02;
            }
        }
        w
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_line(
        &mut self,
        text: &str,
        anchor_world: [f64; 2],
        height_world: f64,
        rot_rad: f64,
        width_factor: f64,
        h_align: f32,
        v_align: f32,
        underlined: bool,
        rgb_col: (u8, u8, u8),
    ) {
        let Some(ref font) = self.font else {
            return;
        };
        let expanded: String = crate::render::expand_single_line_tabs(text.trim(), 512)
            .into_iter()
            .collect();
        let cleaned = expanded.as_str();
        if cleaned.is_empty() {
            return;
        }
        // Compensate the 1.26x em-box cap-height inflation on fallback TrueType fonts so horizontal
        // glyph advance matches AutoCAD engineering typography and respects tight Fit/Aligned compression.
        let wf = ((if width_factor.is_finite() && width_factor > 0.15 {
            width_factor
        } else {
            1.0
        } as f32)
            * 0.79)
            .clamp(0.25, 1.4);
        let mut font_pt = (height_world.abs() * self.vp.scale * 1.26) as f32;
        if font_pt < 1.2 || !font_pt.is_finite() {
            return;
        }
        font_pt = font_pt.min(84.0);
        let (x, y) = self.vp.world_to_pt(anchor_world[0], anchor_world[1]);
        if x < -50.0 || y < -50.0 || x > self.vp.width_pt + 50.0 || y > self.vp.height_pt + 50.0 {
            return;
        }
        let total_rot = if self.vp.do_rot {
            rot_rad + self.vp.sin_a.atan2(self.vp.cos_a)
        } else {
            rot_rad
        };
        let deg_y_down = -(total_rot.to_degrees() as f32);
        let needs_rot = deg_y_down.abs() > 0.5;
        let needs_scale = (wf - 1.0).abs() > 0.04;
        if needs_rot {
            self.surface
                .push_transform(&Transform::from_rotate_at(deg_y_down, x, y));
        }
        if needs_scale {
            self.surface
                .push_transform(&Transform::from_row(wf, 0.0, 0.0, 1.0, x * (1.0 - wf), 0.0));
        }
        self.surface.set_stroke(None);
        self.surface.set_fill(Some(Fill {
            paint: rgb::Color::new(rgb_col.0, rgb_col.1, rgb_col.2).into(),
            opacity: NormalizedF32::ONE,
            rule: FillRule::NonZero,
        }));
        let line_h = font_pt * 1.18;
        let ly = if v_align > 0.75 {
            y + font_pt * 0.86
        } else if v_align > 0.25 {
            y - 0.5 * line_h + font_pt * 0.82
        } else {
            y
        };
        let lw_est = self.estimate_line_width_pt(cleaned, font_pt);
        let lx = x - lw_est * h_align;
        // Preserve multi-space SHX column padding in TTF PDFs by advancing across runs of >=2 spaces
        if cleaned.contains("  ") {
            let mut cur_x = lx;
            let space_adv = font_pt * 0.56;
            let mut idx = 0usize;
            let bytes = cleaned.as_bytes();
            while idx < bytes.len() {
                let mut sp = 0usize;
                while idx + sp < bytes.len() && bytes[idx + sp] == b' ' {
                    sp += 1;
                }
                if sp >= 2 {
                    cur_x += (sp as f32) * space_adv;
                    idx += sp;
                    continue;
                }
                let seg_start = idx;
                while idx < bytes.len() {
                    if bytes[idx] == b' ' && idx + 1 < bytes.len() && bytes[idx + 1] == b' ' {
                        break;
                    }
                    let clen = cleaned[idx..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                    idx += clen;
                }
                let seg = &cleaned[seg_start..idx];
                if !seg.is_empty() {
                    self.surface.draw_text(
                        Point::from_xy(cur_x, ly),
                        font.clone(),
                        font_pt,
                        seg,
                        false,
                        TextDirection::Auto,
                    );
                    cur_x += self.estimate_line_width_pt(seg, font_pt);
                }
            }
        } else {
            self.surface.draw_text(
                Point::from_xy(lx, ly),
                font.clone(),
                font_pt,
                cleaned,
                false,
                TextDirection::Auto,
            );
        }
        if underlined && lw_est > 1.0 {
            let uy = ly + (font_pt * 0.14).max(0.8);
            let mut upb = PathBuilder::new();
            upb.move_to(lx, uy);
            upb.line_to(lx + lw_est, uy);
            if let Some(up) = upb.finish() {
                self.surface.set_fill(None);
                self.surface.set_stroke(Some(Stroke {
                    paint: rgb::Color::new(rgb_col.0, rgb_col.1, rgb_col.2).into(),
                    width: (font_pt * 0.065).clamp(0.35, 1.8),
                    miter_limit: 4.0,
                    line_cap: LineCap::Butt,
                    line_join: LineJoin::Miter,
                    opacity: NormalizedF32::ONE,
                    dash: None,
                }));
                self.surface.draw_path(&up);
            }
        }
        self.text_drawn += 1;
        if needs_scale {
            self.surface.pop();
        }
        if needs_rot {
            self.surface.pop();
        }
    }

    fn emit_polyline(
        &mut self,
        pts: &[[f64; 2]],
        closed: bool,
        rgb_col: (u8, u8, u8),
        width: f32,
        alpha: f32,
        dash: Option<StrokeDash>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let clip_rect = self.vp.clip_rect();
        crate::fidelity_ext::for_each_polyline_chunk(pts, closed, 4096, |chunk, chunk_closed| {
            let raw: Vec<(f64, f64)> = chunk
                .iter()
                .map(|p| self.vp.world_to_pt_f64(p[0], p[1]))
                .filter(|&(x, y)| x.is_finite() && y.is_finite())
                .collect();
            let (runs, keep_closed) =
                crate::render::clip_polyline_f64(&raw, chunk_closed, clip_rect);
            if runs.is_empty() {
                return;
            }
            let mut pb = PathBuilder::new();
            let mut moved = false;
            for run in &runs {
                if run.len() < 2 {
                    continue;
                }
                pb.move_to(run[0].0 as f32, run[0].1 as f32);
                moved = true;
                for &(px, py) in &run[1..] {
                    pb.line_to(px as f32, py as f32);
                }
                if keep_closed {
                    pb.close();
                }
            }
            if moved {
                if let Some(path) = pb.finish() {
                    self.stroke_path(&path, rgb_col, width, alpha, dash.clone());
                }
            }
        });
    }

    fn emit_raster_quad(
        &mut self,
        spec: &crate::rich_ir::raster_vpclip::RasterQuadSpec,
        decoded: &crate::rich_ir::raster_vpclip::DecodedRasterImage,
    ) {
        let img_w = decoded.width.max(1) as f64;
        let img_h = decoded.height.max(1) as f64;
        let spec_w = spec.pixel_size[0].max(1) as f64;
        let spec_h = spec.pixel_size[1].max(1) as f64;
        let sx = spec_w / img_w;
        let sy = spec_h / img_h;
        let u_wx = spec.u_vec[0] * sx;
        let u_wy = spec.u_vec[1] * sx;
        let v_wx = spec.v_vec[0] * sy;
        let v_wy = spec.v_vec[1] * sy;

        let tl_wx = spec.origin[0] + v_wx * img_h;
        let tl_wy = spec.origin[1] + v_wy * img_h;
        let tr_wx = tl_wx + u_wx * img_w;
        let tr_wy = tl_wy + u_wy * img_w;
        let bl_wx = spec.origin[0];
        let bl_wy = spec.origin[1];

        let (tl_px, tl_py) = self.vp.world_to_pt(tl_wx, tl_wy);
        let (tr_px, tr_py) = self.vp.world_to_pt(tr_wx, tr_wy);
        let (bl_px, bl_py) = self.vp.world_to_pt(bl_wx, bl_wy);

        let a = (tr_px - tl_px) / (img_w as f32);
        let ky = (tr_py - tl_py) / (img_w as f32);
        let kx = (bl_px - tl_px) / (img_h as f32);
        let d = (bl_py - tl_py) / (img_h as f32);
        if !(a.is_finite() && ky.is_finite() && kx.is_finite() && d.is_finite()) {
            return;
        }
        let Some(size) = Size::from_wh(img_w as f32, img_h as f32) else {
            return;
        };

        // Fast zero-reencode `/DCTDecode` passthrough for ALL JPEG rasters (including faded rasters
        // via PDF graphics-state `/ca` opacity, avoiding Flate RGB re-encode + `/SMask`).
        let mut used_jpeg_passthrough = false;
        let kimg = decoded
            .raw_jpeg
            .as_ref()
            .and_then(|raw| KrillaImage::from_jpeg(krilla::Data::from(Arc::clone(raw)), true).ok())
            .map(|img| {
                used_jpeg_passthrough = true;
                img
            })
            .unwrap_or_else(|| {
                // Un-premultiply RGBA8 and fold spec.alpha for krilla::Image::from_rgba8
                let mut straight = Vec::with_capacity(decoded.rgba_premul.len());
                let alpha_mul = spec.alpha as u32;
                for px in decoded.rgba_premul.chunks_exact(4) {
                    let pa = px[3] as u32;
                    if pa == 0 {
                        straight.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let r = ((px[0] as u32 * 255 + pa / 2) / pa).min(255) as u8;
                        let g = ((px[1] as u32 * 255 + pa / 2) / pa).min(255) as u8;
                        let b = ((px[2] as u32 * 255 + pa / 2) / pa).min(255) as u8;
                        let eff_a = ((pa * alpha_mul) / 255).min(255) as u8;
                        straight.extend_from_slice(&[r, g, b, eff_a]);
                    }
                }
                KrillaImage::from_rgba8(straight, decoded.width, decoded.height)
            });

        let mut pushed_local_clip = false;
        if let Some(ref poly) = spec.clip_polygon {
            if !spec.clip_inverted && poly.len() >= 3 {
                let mut pb = PathBuilder::new();
                let (x0, y0) = self.vp.world_to_pt(poly[0][0], poly[0][1]);
                pb.move_to(x0, y0);
                for pt in &poly[1..] {
                    let (px, py) = self.vp.world_to_pt(pt[0], pt[1]);
                    pb.line_to(px, py);
                }
                pb.close();
                if let Some(cpath) = pb.finish() {
                    self.surface.push_clip_path(&cpath, &FillRule::NonZero);
                    pushed_local_clip = true;
                }
            }
        }

        let pushed_opacity = used_jpeg_passthrough && spec.alpha < 255;
        if pushed_opacity {
            let op = NormalizedF32::new((spec.alpha as f32 / 255.0).clamp(0.0, 1.0))
                .unwrap_or(NormalizedF32::ONE);
            self.surface.push_opacity(op);
        }
        self.surface
            .push_transform(&Transform::from_row(a, ky, kx, d, tl_px, tl_py));
        self.surface.draw_image(kimg, size);
        self.surface.pop();
        if pushed_opacity {
            self.surface.pop();
        }
        if pushed_local_clip {
            self.surface.pop();
        }
        self.drawn += 1;
    }

    fn emit_all(&mut self) {
        let bg_rgb = match self.lut.theme {
            ThemeMode::Dark => (20, 24, 30),
            ThemeMode::Light | ThemeMode::Bw => (255, 255, 255),
        };
        for prim in &self.ir.primitives {
            let Some(style) = self.ir.styles.get(prim.style_id()) else {
                continue;
            };
            self.switch_ocg_layer(&style.layer_name);
            let base_lw_mul = self.lut.effective_lw_mul(style);
            let alpha_f = (style.alpha as f32) / 255.0;
            let clips_pushed = self.push_clip_chain(prim.clip_id());

            match prim {
                RichPrimitive::StrokePolyline {
                    pts,
                    closed,
                    width_mul,
                    constant_width_world,
                    force_solid,
                    explicit_dash_px,
                    ..
                } => {
                    let rgb_col = self.lut.resolve_resolved(style.color);
                    let w = if *constant_width_world > 1e-6 {
                        ((*constant_width_world * self.vp.scale) as f32)
                            .clamp(self.base_lw * base_lw_mul, 4.0)
                    } else {
                        (self.base_lw * base_lw_mul * *width_mul).max(0.15)
                    };
                    let mut path_len_world = 0.0_f64;
                    for pair in pts.windows(2) {
                        path_len_world += (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
                    }
                    if *closed && pts.len() >= 2 {
                        let a = pts[pts.len() - 1];
                        let b = pts[0];
                        path_len_world += (b[0] - a[0]).hypot(b[1] - a[1]);
                    }
                    let dash = self.resolve_dash(
                        style,
                        *force_solid,
                        *explicit_dash_px,
                        w,
                        path_len_world * self.vp.scale,
                    );
                    self.emit_polyline(pts, *closed, rgb_col, w, alpha_f, dash);
                }
                RichPrimitive::Circle {
                    center,
                    radius,
                    width_mul,
                    force_solid,
                    ..
                } => {
                    let r = radius.abs();
                    let r_pt = r * self.vp.scale;
                    if r_pt >= 0.12 {
                        let rgb_col = self.lut.resolve_resolved(style.color);
                        let w = (self.base_lw * base_lw_mul * *width_mul).max(0.15);
                        let dash = self.resolve_dash(style, *force_solid, None, w, TAU * r_pt);
                        let (cx_f64, cy_f64) = self.vp.world_to_pt_f64(center[0], center[1]);
                        let cr = self.vp.clip_rect();
                        let fully_in_page = dash.is_none()
                            && cx_f64 - r_pt >= cr[0]
                            && cx_f64 + r_pt <= cr[2]
                            && cy_f64 - r_pt >= cr[1]
                            && cy_f64 + r_pt <= cr[3];
                        if fully_in_page {
                            self.emit_cached_solid_circle(
                                cx_f64 as f32,
                                cy_f64 as f32,
                                r_pt,
                                rgb_col,
                                w,
                                alpha_f,
                            );
                        } else {
                            let steps = ((r_pt * TAU / 2.5).ceil() as usize).clamp(16, 72);
                            let mut pts = Vec::with_capacity(steps);
                            for s in 0..steps {
                                let a = TAU * (s as f64) / (steps as f64);
                                pts.push([center[0] + r * a.cos(), center[1] + r * a.sin()]);
                            }
                            self.emit_polyline(&pts, true, rgb_col, w, alpha_f, dash);
                        }
                    }
                }
                RichPrimitive::StrokeSegments(seg_data) => {
                    let crate::rich_ir::StrokeSegmentsData {
                        segments,
                        width_mul,
                        force_solid,
                        hatch_clip_loops,
                        hatch_tiling,
                        ..
                    } = seg_data.as_ref();
                    let rgb_col = self.lut.resolve_resolved(style.color);
                    let w = (self.base_lw * base_lw_mul * *width_mul).max(0.15);
                    let clip_rect = self.vp.clip_rect();
                    // Stage 2: Native `krilla::paint::Pattern` (/PatternType 1) for continuous
                    // parallel/crosshatch CAD HATCH patterns (matches `krilla/examples/stream_builder.rs`).
                    let mut boundary_path: Option<(krilla::geom::Path, FillRule)> = None;
                    if let Some((loops, rule)) = hatch_clip_loops {
                        let mut bpb = PathBuilder::new();
                        let mut any_b = false;
                        for ring in loops {
                            if ring.len() < 3 {
                                continue;
                            }
                            let raw: Vec<(f64, f64)> = ring
                                .iter()
                                .take(65536)
                                .map(|p| self.vp.world_to_pt_f64(p[0], p[1]))
                                .collect();
                            let clipped = crate::render::clip_polygon_f64(&raw, clip_rect);
                            if clipped.len() < 3 {
                                continue;
                            }
                            bpb.move_to(clipped[0].0 as f32, clipped[0].1 as f32);
                            for &(px, py) in &clipped[1..] {
                                bpb.line_to(px as f32, py as f32);
                            }
                            bpb.close();
                            any_b = true;
                        }
                        if any_b {
                            if let Some(bpath) = bpb.finish() {
                                let kr = match rule {
                                    RichFillRule::EvenOdd => FillRule::EvenOdd,
                                    RichFillRule::Winding => FillRule::NonZero,
                                };
                                boundary_path = Some((bpath, kr));
                            }
                        }
                    }

                    let mut rendered_via_pattern = false;
                    if let (Some((ref bpath, kr)), Some(ref families)) = (&boundary_path, hatch_tiling) {
                        let all_tileable = !families.is_empty()
                            && families.len() <= 4
                            && families.iter().all(|f| {
                                let sp = f.spacing_world * self.vp.scale;
                                sp.is_finite() && (1.2..=240.0).contains(&sp)
                            });
                        if all_tileable {
                            let rot_extra = if self.vp.do_rot {
                                self.vp.sin_a.atan2(self.vp.cos_a)
                            } else {
                                0.0
                            };
                            for fam in families {
                                let sp = (fam.spacing_world * self.vp.scale) as f32;
                                let (ox_pt, oy_pt) =
                                    self.vp.world_to_pt_f64(fam.origin_world[0], fam.origin_world[1]);
                                let ang_pdf = -(fam.angle_rad + rot_extra);
                                let ca = ang_pdf.cos() as f32;
                                let sa = ang_pdf.sin() as f32;

                                let mut sb = self.surface.stream_builder();
                                {
                                    let mut pat_surf = sb.surface();
                                    let mut lpb = PathBuilder::new();
                                    let y_mid = sp * 0.5;
                                    lpb.move_to(0.0, y_mid);
                                    lpb.line_to(sp, y_mid);
                                    if let Some(lp) = lpb.finish() {
                                        pat_surf.set_fill(None);
                                        pat_surf.set_stroke(Some(Stroke {
                                            paint: rgb::Color::new(rgb_col.0, rgb_col.1, rgb_col.2)
                                                .into(),
                                            width: w.max(0.15),
                                            miter_limit: 4.0,
                                            line_cap: LineCap::Butt,
                                            line_join: LineJoin::Miter,
                                            opacity: NormalizedF32::new(alpha_f.clamp(0.02, 1.0))
                                                .unwrap_or(NormalizedF32::ONE),
                                            dash: None,
                                        }));
                                        pat_surf.draw_path(&lp);
                                    }
                                    pat_surf.finish();
                                }
                                let pat_stream = sb.finish();
                                // Offset origin by -0.5*sp along rotated Y normal so line passes through origin,
                                // then reduce translation modulo tile period `sp` in rotated basis so identical
                                // hatches across the drawing deduplicate into ONE `/Pattern` object in krilla.
                                let raw_tx = (ox_pt as f32) + sa * (sp * 0.5);
                                let raw_ty = (oy_pt as f32) - ca * (sp * 0.5);
                                let (tx, ty) = if sp > 1e-4 {
                                    let u = (raw_tx * ca + raw_ty * sa).rem_euclid(sp);
                                    let v = (-raw_tx * sa + raw_ty * ca).rem_euclid(sp);
                                    (u * ca - v * sa, u * sa + v * ca)
                                } else {
                                    (raw_tx, raw_ty)
                                };
                                let pattern = Pattern {
                                    stream: pat_stream,
                                    transform: Transform::from_row(ca, sa, -sa, ca, tx, ty),
                                    width: sp,
                                    height: sp,
                                };
                                self.surface.set_stroke(None);
                                self.surface.set_fill(Some(Fill {
                                    paint: pattern.into(),
                                    opacity: NormalizedF32::ONE,
                                    rule: *kr,
                                }));
                                self.surface.draw_path(bpath);
                                self.drawn += 1;
                            }
                            rendered_via_pattern = true;
                        }
                    }

                    if !rendered_via_pattern {
                        let max_seg_pt = segments
                            .iter()
                            .map(|(a, b)| (b[0] - a[0]).hypot(b[1] - a[1]) * self.vp.scale)
                            .fold(0.0_f64, f64::max);
                        let dash = self.resolve_dash(style, *force_solid, None, w, max_seg_pt);
                        let mut pushed_hatch_clip = false;
                        if let Some((ref bpath, kr)) = boundary_path {
                            self.surface.push_clip_path(bpath, &kr);
                            pushed_hatch_clip = true;
                        }
                        for chunk in segments.chunks(4096) {
                            let mut pb = PathBuilder::new();
                            let mut any = false;
                            for &(a, b) in chunk {
                                let p0 = self.vp.world_to_pt_f64(a[0], a[1]);
                                let p1 = self.vp.world_to_pt_f64(b[0], b[1]);
                                if let Some((c0, c1)) =
                                    crate::render::clip_segment_f64(p0, p1, clip_rect)
                                {
                                    pb.move_to(c0.0 as f32, c0.1 as f32);
                                    pb.line_to(c1.0 as f32, c1.1 as f32);
                                    any = true;
                                }
                            }
                            if any {
                                if let Some(path) = pb.finish() {
                                    self.stroke_path(&path, rgb_col, w, alpha_f, dash.clone());
                                }
                            }
                        }
                        if pushed_hatch_clip {
                            self.surface.pop();
                        }
                    }
                }
                RichPrimitive::FilledContours {
                    contours,
                    fill_rule,
                    use_fill_palette,
                    alpha_override,
                    gradient,
                    ..
                } => {
                    let rgb_col = if *use_fill_palette {
                        self.lut.resolve_fill_resolved(style.color)
                    } else {
                        self.lut.resolve_resolved(style.color)
                    };
                    let eff_alpha = alpha_override
                        .map(|a| (a as f32) / 255.0)
                        .unwrap_or(alpha_f);
                    let kr = match fill_rule {
                        RichFillRule::EvenOdd => FillRule::EvenOdd,
                        RichFillRule::Winding => FillRule::NonZero,
                    };
                    let clip_rect = self.vp.clip_rect();
                    let mut pb = PathBuilder::new();
                    let mut any = false;
                    let (mut gx0, mut gy0, mut gx1, mut gy1) =
                        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
                    for ring in contours {
                        if ring.len() < 3 {
                            continue;
                        }
                        let raw: Vec<(f64, f64)> = ring
                            .iter()
                            .take(65536)
                            .map(|p| self.vp.world_to_pt_f64(p[0], p[1]))
                            .collect();
                        let clipped = crate::render::clip_polygon_f64(&raw, clip_rect);
                        if clipped.len() < 3 {
                            continue;
                        }
                        let x0 = clipped[0].0 as f32;
                        let y0 = clipped[0].1 as f32;
                        gx0 = gx0.min(x0);
                        gy0 = gy0.min(y0);
                        gx1 = gx1.max(x0);
                        gy1 = gy1.max(y0);
                        pb.move_to(x0, y0);
                        for &(px, py) in &clipped[1..] {
                            let fx = px as f32;
                            let fy = py as f32;
                            gx0 = gx0.min(fx);
                            gy0 = gy0.min(fy);
                            gx1 = gx1.max(fx);
                            gy1 = gy1.max(fy);
                            pb.line_to(fx, fy);
                        }
                        pb.close();
                        any = true;
                    }
                    if any {
                        if let Some(path) = pb.finish() {
                            if let Some(g) = gradient {
                                if gx0 < gx1 && gy0 < gy1 {
                                    let c0 = self.lut.resolve_fill_resolved(g.color0);
                                    let c1 = self.lut.resolve_fill_resolved(g.color1);
                                    let rot_extra = if self.vp.do_rot {
                                        self.vp.sin_a.atan2(self.vp.cos_a)
                                    } else {
                                        0.0
                                    };
                                    let ang_pdf = -(g.angle_rad + rot_extra);
                                    let cx = (gx0 + gx1) * 0.5;
                                    let cy = (gy0 + gy1) * 0.5;
                                    let half = (((gx1 - gx0) * 0.5).hypot((gy1 - gy0) * 0.5)).max(1.0);
                                    let dx = (ang_pdf.cos() as f32) * half;
                                    let dy = (ang_pdf.sin() as f32) * half;
                                    let grad = LinearGradient {
                                        x1: cx - dx,
                                        y1: cy - dy,
                                        x2: cx + dx,
                                        y2: cy + dy,
                                        transform: Transform::identity(),
                                        spread_method: SpreadMethod::Pad,
                                        stops: vec![
                                            Stop {
                                                offset: NormalizedF32::ZERO,
                                                color: rgb::Color::new(c0.0, c0.1, c0.2).into(),
                                                opacity: NormalizedF32::ONE,
                                            },
                                            Stop {
                                                offset: NormalizedF32::ONE,
                                                color: rgb::Color::new(c1.0, c1.1, c1.2).into(),
                                                opacity: NormalizedF32::ONE,
                                            },
                                        ],
                                        anti_alias: true,
                                    };
                                    self.surface.set_stroke(None);
                                    self.surface.set_fill(Some(Fill {
                                        paint: grad.into(),
                                        opacity: NormalizedF32::new(eff_alpha.clamp(0.02, 1.0))
                                            .unwrap_or(NormalizedF32::ONE),
                                        rule: kr,
                                    }));
                                    self.surface.draw_path(&path);
                                    self.drawn += 1;
                                } else {
                                    self.fill_path(&path, rgb_col, eff_alpha, kr);
                                }
                            } else {
                                self.fill_path(&path, rgb_col, eff_alpha, kr);
                            }
                        }
                    }
                }
                RichPrimitive::WipeoutMask { polygon, .. } => {
                    if polygon.len() >= 3 {
                        let raw: Vec<(f64, f64)> = polygon
                            .iter()
                            .map(|p| self.vp.world_to_pt_f64(p[0], p[1]))
                            .collect();
                        let clipped = crate::render::clip_polygon_f64(&raw, self.vp.clip_rect());
                        if clipped.len() >= 3 {
                            let mut pb = PathBuilder::new();
                            pb.move_to(clipped[0].0 as f32, clipped[0].1 as f32);
                            for &(px, py) in &clipped[1..] {
                                pb.line_to(px as f32, py as f32);
                            }
                            pb.close();
                            if let Some(path) = pb.finish() {
                                self.fill_path(&path, bg_rgb, 1.0, FillRule::NonZero);
                            }
                        }
                    }
                }
                RichPrimitive::RasterQuad(rq) => {
                    self.emit_raster_quad(&rq.spec, &rq.decoded);
                }
                RichPrimitive::PointMarker { pos, .. } => {
                    let rgb_col = self.lut.resolve_resolved(style.color);
                    let (cx, cy) = self.vp.world_to_pt(pos[0], pos[1]);
                    self.emit_cached_point_marker(cx, cy, rgb_col, alpha_f);
                }
                RichPrimitive::PositionedText(pt_data) => {
                    let crate::rich_ir::PositionedTextData {
                        text,
                        anchor_world,
                        height_world,
                        width_factor,
                        rotation_rad,
                        align_x,
                        align_y,
                        underlined,
                        ..
                    } = pt_data.as_ref();
                    let rgb_col = self.lut.resolve_resolved(style.color);
                    self.draw_text_line(
                        text,
                        *anchor_world,
                        *height_world,
                        *rotation_rad,
                        *width_factor,
                        *align_x,
                        *align_y,
                        *underlined,
                        rgb_col,
                    );
                }
            }

            self.pop_clips(clips_pushed);
        }
        self.close_ocg_layer();
    }

    fn draw_coord_grid(&mut self, target_bbox: (f64, f64, f64, f64), divisions: usize) {
        let divs = divisions.clamp(2, 8);
        let grid_col = match self.lut.theme {
            ThemeMode::Dark => (95, 115, 140),
            _ => (180, 192, 206),
        };
        let label_col = match self.lut.theme {
            ThemeMode::Dark => (215, 225, 238),
            _ => (60, 72, 88),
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
                1.0,
                Some(StrokeDash {
                    array: vec![2.5, 2.5],
                    offset: 0.0,
                }),
            );
        }
        if let Some(font) = self.font.clone() {
            self.surface.set_stroke(None);
            self.surface.set_fill(Some(Fill {
                paint: rgb::Color::new(label_col.0, label_col.1, label_col.2).into(),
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

#[allow(clippy::too_many_arguments)]
fn render_prepared_into_pdf_doc<'a>(
    pdf_doc: &mut Document,
    doc: &'a CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'a>,
    label: &str,
    theme: ThemeMode,
    ctb: Option<&CtbMap>,
    bbox_opt: Option<(f64, f64, f64, f64)>,
    font: Option<KrillaFont>,
    font_scan: Option<(&LazyFont, &str)>,
    coord_grid: bool,
    revcloud_boxes: &[(f64, f64, f64, f64, [u8; 3])],
    layer_filter: Option<&std::collections::HashSet<String>>,
    layer_names: &mut Vec<String>,
    layer_map: &mut HashMap<String, usize>,
) -> Result<PdfPageInfo, String> {
    let target_bbox = if let Some((x0, y0, x1, y1)) = bbox_opt {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err("InvalidBBox: bbox coordinates must be finite numbers".to_string());
        }
        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    } else if let Some(sb) = prepared.smart_bbox {
        sb
    } else {
        return Err("Empty drawing: no drawable bounding box".to_string());
    };

    let vp = PdfViewport::from_bbox(target_bbox, prepared.ucs_deg);
    let margin = 8.0 / vp.scale.max(1e-9);
    let opts = RichBuildOptions {
        px_per_unit: vp.scale,
        cull_bbox: Some([
            target_bbox.0 - margin,
            target_bbox.1 - margin,
            target_bbox.2 + margin,
            target_bbox.3 + margin,
        ]),
        view_span_world: ((vp.width_pt.max(vp.height_pt) as f64) / vp.scale.max(1e-9)) * 2.0,
        allow_subpixel_cull: true,
        allow_mega_guard: true,
        text_only: false,
        expand_complex_linetypes: true,
        generate_hatch_patterns: true,
        decode_rasters: true,
        shx_dir: None,
        layer_filter: layer_filter.cloned(),
    };
    let ir = build_rich_scene_ir_prepared(doc, parent_path, prepared, &opts);
    let missing_glyphs = scan_ir_missing_glyphs(
        &ir,
        font_scan.map(|(f, _)| f),
        font_scan.map(|(_, s)| s),
    );

    let mut page_settings = PageSettings::from_wh(vp.width_pt, vp.height_pt)
        .ok_or_else(|| "Invalid PDF page size".to_string())?;
    if !label.trim().is_empty() {
        page_settings = page_settings.with_page_label(krilla::page::PageLabel::new(
            None,
            Some(label.to_string()),
            None,
        ));
    }
    let mut page = pdf_doc.start_page_with(page_settings);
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
    let base_lw = if prepared.visible_entities > 60_000 {
        0.26
    } else {
        0.36
    };

    let (drawn, text_drawn) = {
        let mut emitter = PdfEmitter::new(
            &ir,
            &lut,
            vp,
            &mut surface,
            font,
            font_scan.map(|(f, _)| f),
            base_lw,
            layer_names,
            layer_map,
        );
        emitter.emit_all();

        for &(rx0, ry0, rx1, ry1, rgb_col) in revcloud_boxes {
            let (px0, py0) = emitter.vp.world_to_pt(rx0, ry0);
            let (px1, py1) = emitter.vp.world_to_pt(rx1, ry1);
            let lx = px0.min(px1) - 5.0;
            let rx = px0.max(px1) + 5.0;
            let ty = py0.min(py1) - 5.0;
            let by = py0.max(py1) + 5.0;
            let cloud_pts = scalloped_revcloud_pts(lx, ty, rx, by);
            if cloud_pts.len() >= 3 {
                let mut pb = PathBuilder::new();
                pb.move_to(cloud_pts[0].0, cloud_pts[0].1);
                for &(cx, cy) in &cloud_pts[1..] {
                    pb.line_to(cx, cy);
                }
                pb.close();
                if let Some(p) = pb.finish() {
                    let col = (rgb_col[0], rgb_col[1], rgb_col[2]);
                    emitter.fill_path(&p, col, 0.12, FillRule::NonZero);
                    emitter.stroke_path(&p, col, 1.35, 1.0, None);
                }
            }
        }

        if coord_grid {
            emitter.draw_coord_grid(target_bbox, 4);
        }

        (emitter.drawn, emitter.text_drawn)
    };

    surface.finish();
    page.finish();

    Ok(PdfPageInfo {
        layout: prepared.decoded_layout.clone(),
        label: label.to_string(),
        width_pt: vp.width_pt,
        height_pt: vp.height_pt,
        bbox: crate::round_bbox4_like_inspect([
            target_bbox.0,
            target_bbox.1,
            target_bbox.2,
            target_bbox.3,
        ]),
        visible_entities: prepared.visible_entities,
        drawn_primitives: drawn,
        text_drawn,
        missing_glyphs,
    })
}

fn attach_page_outlines(pdf_doc: &mut Document, pages: &[PdfPageInfo]) {
    if pages.len() <= 1 {
        return;
    }
    let mut outline = Outline::new();
    for (idx, info) in pages.iter().enumerate() {
        let title = if info.label.is_empty() {
            info.layout.clone()
        } else {
            info.label.clone()
        };
        let dest = XyzDestination::new(idx, Point::from_xy(0.0, 0.0));
        outline.push_child(OutlineNode::new(title, dest));
    }
    pdf_doc.set_outline(outline);
}

fn parse_theme(s: &str) -> ThemeMode {
    ThemeMode::parse(s)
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
    export_pdf_impl_with_layers(
        path_str,
        out_path_str,
        layout_arg,
        auto_rotate,
        theme_str,
        bbox_opt,
        font_path,
        ctb_path,
        coord_grid,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn export_pdf_impl_with_layers(
    path_str: &str,
    out_path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme_str: &str,
    bbox_opt: Option<(f64, f64, f64, f64)>,
    font_path: Option<&str>,
    ctb_path: Option<&str>,
    coord_grid: bool,
    layers: Option<&[String]>,
) -> Result<PdfExportOutcome, String> {
    let layer_filter = layers.and_then(|ls| {
        let s: std::collections::HashSet<String> = ls
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        if s.is_empty() { None } else { Some(s) }
    });
    let path = Path::new(path_str);
    let (doc, probe, doc_hit) = load_cached_doc(path)?;
    let mut degraded_reasons: Vec<String> = Vec::new();
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    crate::append_doc_degraded_reasons(&mut degraded_reasons, &probe, &xref_status);
    let theme = parse_theme(theme_str);
    let ctb = match ctb_path {
        Some(p) if !p.trim().is_empty() => Some(parse_ctb_file(Path::new(p))),
        _ => None,
    };
    let font = load_krilla_font(font_path);
    let font_scan_pair = load_font_with_source(font_path);
    let font_scan = font_scan_pair
        .as_ref()
        .map(|(f, s)| (f.as_ref(), s.as_str()));
    let mut pdf_doc = Document::new_with(krilla::SerializeSettings {
        enable_tagging: false,
        ..Default::default()
    });
    let pdf_title = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("CAD Drawing")
        .to_string();
    pdf_doc.set_metadata(
        krilla::metadata::Metadata::new()
            .title(pdf_title)
            .creator("maiyulao-cad".to_string())
            .producer(format!("maiyulao-cad {} + krilla", crate::CORE_VERSION)),
    );
    let mut pages = Vec::new();
    let mut layer_names: Vec<String> = Vec::new();
    let mut layer_map: HashMap<String, usize> = HashMap::new();

    if layout_arg.eq_ignore_ascii_case("all") {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(path));
        let layer_states = build_layer_states(&doc);
        let all_layouts = collect_layouts(&doc);
        for (raw_name, br_h) in all_layouts {
            let ents = layout_entities(&doc, br_h);
            let has_vis = ents.iter().any(|e| entity_is_visible(e, &layer_states));
            if !has_vis {
                continue;
            }
            let decoded = decode_ctx.decode_text(&raw_name, "");
            let prepared = PreparedLayout::prepare_for_block(
                &doc,
                path,
                raw_name,
                br_h,
                ents,
                layer_states.clone(),
                auto_rotate,
                true,
            );
            if let Ok(info) = render_prepared_into_pdf_doc(
                &mut pdf_doc,
                &doc,
                path,
                &prepared,
                &decoded,
                theme,
                ctb.as_ref(),
                None,
                font.clone(),
                font_scan,
                coord_grid,
                &[],
                layer_filter.as_ref(),
                &mut layer_names,
                &mut layer_map,
            ) {
                pages.push(info);
            }
        }
        if pages.is_empty() {
            return Err("No non-empty layouts found for --layout all".to_string());
        }
    } else {
        let prepared = PreparedLayout::prepare(&doc, path, layout_arg, auto_rotate, bbox_opt.is_none())?;
        let label = prepared.decoded_layout.clone();
        let info = render_prepared_into_pdf_doc(
            &mut pdf_doc,
            &doc,
            path,
            &prepared,
            &label,
            theme,
            ctb.as_ref(),
            bbox_opt,
            font,
            font_scan,
            coord_grid,
            &[],
            layer_filter.as_ref(),
            &mut layer_names,
            &mut layer_map,
        )?;
        pages.push(info);
    }

    attach_page_outlines(&mut pdf_doc, &pages);
    let raw_pdf_bytes = pdf_doc
        .finish()
        .map_err(|e| format!("krilla PDF finalize failed: {e:?}"))?;
    let pdf_bytes = inject_pdf_ocg_layers(raw_pdf_bytes, &layer_names);
    let out_p = Path::new(out_path_str);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(out_p, &pdf_bytes).map_err(|e| format!("Failed writing PDF: {e}"))?;
    let size_kb = (pdf_bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    let total_pages = pages.len();
    let missing_glyphs = merge_missing_glyphs(
        pages.iter().filter_map(|p| p.missing_glyphs.clone()),
    );
    let degraded = !degraded_reasons.is_empty();
    Ok(PdfExportOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        pages,
        total_pages,
        size_kb,
        doc_cache_hit: doc_hit,
        missing_glyphs,
        degraded,
        degraded_reasons,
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
    let path = Path::new(path_str);
    let (doc, probe, doc_hit) = load_cached_doc(path)?;
    let mut degraded_reasons: Vec<String> = Vec::new();
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    crate::append_doc_degraded_reasons(&mut degraded_reasons, &probe, &xref_status);
    let layer_states = build_layer_states(&doc);
    let (raw_layout, br_h, ents, _summaries) =
        resolve_active_layout(&doc, layout_arg, &layer_states)?;
    let prepared = PreparedLayout::prepare_for_block(
        &doc,
        path,
        raw_layout,
        br_h,
        ents,
        layer_states,
        auto_rotate,
        false,
    );
    let theme = parse_theme(theme_str);
    let ctb = match ctb_path {
        Some(p) if !p.trim().is_empty() => Some(parse_ctb_file(Path::new(p))),
        _ => None,
    };
    let font = load_krilla_font(font_path);
    let font_scan_pair = load_font_with_source(font_path);
    let font_scan = font_scan_pair
        .as_ref()
        .map(|(f, s)| (f.as_ref(), s.as_str()));
    let mut pdf_doc = Document::new_with(krilla::SerializeSettings {
        enable_tagging: false,
        ..Default::default()
    });
    let pdf_title = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("CAD Drawing")
        .to_string();
    pdf_doc.set_metadata(
        krilla::metadata::Metadata::new()
            .title(pdf_title)
            .creator("maiyulao-cad".to_string())
            .producer(format!("maiyulao-cad {} + krilla", crate::CORE_VERSION)),
    );
    let mut pages = Vec::with_capacity(frames.len());
    let mut layer_names: Vec<String> = Vec::new();
    let mut layer_map: HashMap<String, usize> = HashMap::new();

    for (label, bbox) in frames {
        let info = render_prepared_into_pdf_doc(
            &mut pdf_doc,
            &doc,
            path,
            &prepared,
            label,
            theme,
            ctb.as_ref(),
            Some(*bbox),
            font.clone(),
            font_scan,
            false,
            &[],
            None,
            &mut layer_names,
            &mut layer_map,
        )?;
        pages.push(info);
    }

    attach_page_outlines(&mut pdf_doc, &pages);
    let raw_pdf_bytes = pdf_doc
        .finish()
        .map_err(|e| format!("krilla PDF finalize failed: {e:?}"))?;
    let pdf_bytes = inject_pdf_ocg_layers(raw_pdf_bytes, &layer_names);
    let out_p = Path::new(out_path_str);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(out_p, &pdf_bytes).map_err(|e| format!("Failed writing PDF: {e}"))?;
    let size_kb = (pdf_bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    let total_pages = pages.len();
    let missing_glyphs = merge_missing_glyphs(
        pages.iter().filter_map(|p| p.missing_glyphs.clone()),
    );
    let degraded = !degraded_reasons.is_empty();
    Ok(PdfExportOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        pages,
        total_pages,
        size_kb,
        doc_cache_hit: doc_hit,
        missing_glyphs,
        degraded,
        degraded_reasons,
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
    let path = Path::new(path_b);
    let (doc, probe, doc_hit) = load_cached_doc(path)?;
    let mut degraded_reasons: Vec<String> = Vec::new();
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    crate::append_doc_degraded_reasons(&mut degraded_reasons, &probe, &xref_status);
    let prepared = PreparedLayout::prepare(&doc, path, layout_arg, auto_rotate, true)?;
    let theme = parse_theme(theme_str);
    let font = load_krilla_font(font_path);
    let font_scan_pair = load_font_with_source(font_path);
    let font_scan = font_scan_pair
        .as_ref()
        .map(|(f, s)| (f.as_ref(), s.as_str()));
    let mut pdf_doc = Document::new_with(krilla::SerializeSettings {
        enable_tagging: false,
        ..Default::default()
    });
    let pdf_title = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("CAD Drawing")
        .to_string();
    pdf_doc.set_metadata(
        krilla::metadata::Metadata::new()
            .title(pdf_title)
            .creator("maiyulao-cad".to_string())
            .producer(format!("maiyulao-cad {} + krilla", crate::CORE_VERSION)),
    );
    let mut layer_names: Vec<String> = Vec::new();
    let mut layer_map: HashMap<String, usize> = HashMap::new();
    let info = render_prepared_into_pdf_doc(
        &mut pdf_doc,
        &doc,
        path,
        &prepared,
        "DIFF_REDLINE",
        theme,
        None,
        None,
        font,
        font_scan,
        false,
        revcloud_boxes,
        None,
        &mut layer_names,
        &mut layer_map,
    )?;
    let raw_pdf_bytes = pdf_doc
        .finish()
        .map_err(|e| format!("krilla diff PDF finalize failed: {e:?}"))?;
    let pdf_bytes = inject_pdf_ocg_layers(raw_pdf_bytes, &layer_names);
    let out_p = Path::new(out_path_str);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(out_p, &pdf_bytes).map_err(|e| format!("Failed writing diff PDF: {e}"))?;
    let size_kb = (pdf_bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    let missing_glyphs = info.missing_glyphs.clone();
    let degraded = !degraded_reasons.is_empty();
    Ok(PdfExportOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        pages: vec![info],
        total_pages: 1,
        size_kb,
        doc_cache_hit: doc_hit,
        missing_glyphs,
        degraded,
        degraded_reasons,
    })
}

// ============================================================================
// PDF 1.5 Optional Content Groups (/OCProperties & /OC BDC..EMC) Incremental Injector
// ============================================================================

fn encode_pdf_utf16be_hex(s: &str) -> String {
    let mut out = String::with_capacity(6 + s.len() * 4);
    out.push_str("<FEFF");
    for u in s.encode_utf16() {
        out.push_str(&format!("{u:04X}"));
    }
    out.push('>');
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    memchr::memmem::find(haystack, needle)
}

fn find_subslice_rev(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    memchr::memmem::rfind(haystack, needle)
}

fn parse_u32_after(haystack: &[u8], key: &[u8]) -> Option<u32> {
    let pos = find_subslice(haystack, key)?;
    let mut i = pos + key.len();
    while i < haystack.len() && haystack[i].is_ascii_whitespace() {
        i += 1;
    }
    let start = i;
    while i < haystack.len() && haystack[i].is_ascii_digit() {
        i += 1;
    }
    std::str::from_utf8(&haystack[start..i]).ok()?.parse::<u32>().ok()
}

fn parse_xref_offsets(pdf: &[u8], xref_pos: usize) -> HashMap<u32, usize> {
    let mut map = HashMap::new();
    let Some(slice) = pdf.get(xref_pos..) else {
        return map;
    };
    let text = String::from_utf8_lossy(slice);
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return map;
    };
    if first.trim() != "xref" {
        return map;
    }
    while let Some(hdr) = lines.next() {
        let ht = hdr.trim();
        if ht.starts_with("trailer") {
            break;
        }
        let mut parts = ht.split_whitespace();
        let (Some(start_s), Some(cnt_s)) = (parts.next(), parts.next()) else {
            break;
        };
        let (Ok(start_id), Ok(cnt)) = (start_s.parse::<u32>(), cnt_s.parse::<u32>()) else {
            break;
        };
        for idx in 0..cnt {
            let Some(entry) = lines.next() else {
                break;
            };
            let mut ep = entry.split_whitespace();
            if let (Some(off_s), Some(_gen_s), Some("n")) = (ep.next(), ep.next(), ep.next()) {
                if let Ok(off) = off_s.parse::<usize>() {
                    map.insert(start_id + idx, off);
                }
            }
        }
    }
    map
}

fn extract_obj_body<'a>(pdf: &'a [u8], off: usize) -> Option<&'a [u8]> {
    let slice = pdf.get(off..)?;
    let obj_kw = find_subslice(slice, b"obj")?;
    let body_start = obj_kw + 3;
    let end_kw = find_subslice(&slice[body_start..], b"endobj")?;
    Some(&slice[body_start..body_start + end_kw])
}

/// Streaming 12-line sliding-window OCG marker rewriter: decompresses a page `/Contents`
/// stream directly through a `BufReader` into a `ZlibEncoder` without ever materializing
/// the full uncompressed stream, `Vec<&str>` line array, or rewritten `String` in RAM.
fn rewrite_stream_with_ocg_markers_streaming(
    raw_stream: &[u8],
    is_flate: bool,
    max_layers: usize,
) -> Option<(Vec<u8>, bool)> {
    use std::collections::VecDeque;
    use std::io::{BufRead, BufReader};

    let reader: Box<dyn Read> = if is_flate {
        Box::new(ZlibDecoder::new(raw_stream))
    } else {
        Box::new(raw_stream)
    };
    let mut br = BufReader::with_capacity(32 * 1024, reader);
    let mut enc = ZlibEncoder::new(Vec::with_capacity(raw_stream.len().min(64 * 1024)), Compression::default());
    let mut window: VecDeque<String> = VecDeque::with_capacity(14);
    let mut raw_buf: Vec<u8> = Vec::with_capacity(256);
    let mut eof = false;

    let refill = |br: &mut BufReader<Box<dyn Read>>,
                      win: &mut VecDeque<String>,
                      buf: &mut Vec<u8>,
                      eof: &mut bool|
     -> Result<(), ()> {
        while win.len() < 13 && !*eof {
            buf.clear();
            let n = br.read_until(b'\n', buf).map_err(|_| ())?;
            if n == 0 {
                *eof = true;
                break;
            }
            while buf.ends_with(b"\n") || buf.ends_with(b"\r") {
                buf.pop();
            }
            win.push_back(String::from_utf8_lossy(buf).into_owned());
        }
        Ok(())
    };

    let mut ocg_open = false;
    let mut touched = false;

    loop {
        refill(&mut br, &mut window, &mut raw_buf, &mut eof).ok()?;
        if window.is_empty() {
            break;
        }
        let trimmed = window[0].trim();
        let is_q_sentinel = (trimmed == "q" || trimmed.starts_with("q "))
            && (0..=6).any(|k| window.get(k).is_some_and(|l| l.contains("-912345 -912345 m")));
        if is_q_sentinel || trimmed.contains("-912345 -912345 m") {
            let mut end_rel = 0usize;
            let mut sentinel_x1: Option<f64> = None;
            let scan_limit = window.len().min(12);
            for j in 0..scan_limit {
                let lj = window[j].trim();
                if let Some(pos) = lj.find("-912345 -912345 m") {
                    let after = &lj[pos + "-912345 -912345 m".len()..];
                    if let Some(tok) = after.split_whitespace().next() {
                        sentinel_x1 = tok.parse::<f64>().ok();
                    }
                }
                end_rel = j;
                if is_q_sentinel && (lj == "Q" || lj.ends_with(" Q")) {
                    break;
                }
                if !is_q_sentinel && (lj.ends_with(" S") || lj == "S" || lj.ends_with(" Q")) {
                    break;
                }
            }
            if let Some(x1) = sentinel_x1 {
                touched = true;
                if x1 < -912_345.5 {
                    let layer_idx = ((-912_345.0 - x1).round() as isize - 1).max(0) as usize;
                    if layer_idx < max_layers {
                        if ocg_open {
                            enc.write_all(b"EMC\n").ok()?;
                        }
                        enc.write_all(format!("/OC /OC{layer_idx} BDC\n").as_bytes())
                            .ok()?;
                        ocg_open = true;
                    }
                } else if x1 > -912_344.5 && ocg_open {
                    enc.write_all(b"EMC\n").ok()?;
                    ocg_open = false;
                }
                for _ in 0..=end_rel {
                    let _ = window.pop_front();
                }
                continue;
            }
        }
        if let Some(line) = window.pop_front() {
            enc.write_all(line.as_bytes()).ok()?;
            enc.write_all(b"\n").ok()?;
        }
    }

    if ocg_open {
        enc.write_all(b"EMC\n").ok()?;
    }
    let compressed = enc.finish().ok()?;
    Some((compressed, touched))
}

/// Rebuild a compact single-xref PDF 1.5 adding `/OCProperties`, `/Type /OCG` layer objects,
/// page `/Resources /Properties`, and streaming `/OC /OCn BDC ... EMC` page content streams.
/// Eliminates the ~2x disk bloat and 9–16x RAM peak of PDF incremental-update patching.
fn inject_pdf_ocg_layers(pdf: Vec<u8>, layer_names: &[String]) -> Vec<u8> {
    if layer_names.is_empty() {
        return pdf;
    }
    let Some(startxref_pos) = find_subslice_rev(&pdf, b"startxref") else {
        return pdf;
    };
    let tail = &pdf[startxref_pos..];
    let Some(prev_xref) = parse_u32_after(tail, b"startxref") else {
        return pdf;
    };
    let Some(trailer_pos) = find_subslice_rev(&pdf[..startxref_pos], b"trailer") else {
        return pdf;
    };
    let trailer_slice = &pdf[trailer_pos..startxref_pos];
    let Some(orig_size) = parse_u32_after(trailer_slice, b"/Size") else {
        return pdf;
    };
    let Some(root_id) = parse_u32_after(trailer_slice, b"/Root") else {
        return pdf;
    };
    let mut extra_trailer = String::new();
    if let Some(id_pos) = find_subslice(trailer_slice, b"/ID") {
        let rest = &trailer_slice[id_pos..];
        if let Some(rb) = rest.iter().position(|&b| b == b']') {
            if let Ok(id_frag) = std::str::from_utf8(&rest[..=rb]) {
                extra_trailer.push_str(id_frag);
            }
        }
    }
    if let Some(info_id) = parse_u32_after(trailer_slice, b"/Info") {
        extra_trailer.push_str(&format!("/Info {info_id} 0 R"));
    }

    let xref_map = parse_xref_offsets(&pdf, prev_xref as usize);
    if !xref_map.contains_key(&root_id) || xref_map.is_empty() {
        return pdf;
    }

    // Identify page /Resources and /Contents indirect object IDs.
    let mut page_res_ids: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut page_cnt_ids: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut sorted_ids: Vec<u32> = xref_map.keys().copied().collect();
    sorted_ids.sort_unstable();
    for &oid in &sorted_ids {
        let Some(&off) = xref_map.get(&oid) else {
            continue;
        };
        let Some(body) = extract_obj_body(&pdf, off) else {
            continue;
        };
        let is_page = (find_subslice(body, b"/Type/Page").is_some()
            || find_subslice(body, b"/Type /Page").is_some())
            && find_subslice(body, b"/Type/Pages").is_none()
            && find_subslice(body, b"/Type /Pages").is_none();
        if !is_page {
            continue;
        }
        if let Some(rid) = parse_u32_after(body, b"/Resources") {
            page_res_ids.insert(rid);
        }
        if let Some(cid) = parse_u32_after(body, b"/Contents") {
            page_cnt_ids.insert(cid);
        }
    }

    // Pre-build OCG reference strings for Catalog and Page /Resources.
    let ocg_base_id = orig_size;
    let mut ocg_refs = String::new();
    let mut props_entries = String::new();
    for idx in 0..layer_names.len() {
        let oid = ocg_base_id + (idx as u32);
        if !ocg_refs.is_empty() {
            ocg_refs.push(' ');
        }
        ocg_refs.push_str(&format!("{oid} 0 R"));
        props_entries.push_str(&format!("/OC{idx} {oid} 0 R"));
    }
    let oc_props = format!(
        "/OCProperties<</OCGs[{ocg_refs}]/D<</Name(CAD Layers)/BaseState/ON/Order[{ocg_refs}]/ON[{ocg_refs}]>>>>"
    );
    let prop_str = format!("/Properties<<{props_entries}>>");

    // Single compact output buffer (copy header + emit each object once, replacing only modified ones).
    let header_end = sorted_ids
        .first()
        .and_then(|id| xref_map.get(id).copied())
        .unwrap_or(0)
        .min(pdf.len());
    let new_size = orig_size + (layer_names.len() as u32);
    let mut out = Vec::with_capacity(pdf.len() + layer_names.len() * 96 + 1024);
    out.extend_from_slice(&pdf[..header_end]);
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }

    let mut new_offsets: Vec<Option<usize>> = vec![None; new_size as usize];

    for &oid in &sorted_ids {
        let Some(&off) = xref_map.get(&oid) else {
            continue;
        };
        let Some(body) = extract_obj_body(&pdf, off) else {
            return pdf;
        };
        if (oid as usize) < new_offsets.len() {
            new_offsets[oid as usize] = Some(out.len());
        }
        out.extend_from_slice(format!("{oid} 0 obj\n").as_bytes());
        if oid == root_id {
            if let Some(root_close) = find_subslice_rev(body, b">>") {
                out.extend_from_slice(&body[..root_close]);
                out.extend_from_slice(oc_props.as_bytes());
                out.extend_from_slice(&body[root_close..]);
            } else {
                out.extend_from_slice(body);
            }
        } else if page_res_ids.contains(&oid) {
            if let Some(rclose) = find_subslice_rev(body, b">>") {
                out.extend_from_slice(&body[..rclose]);
                out.extend_from_slice(prop_str.as_bytes());
                out.extend_from_slice(&body[rclose..]);
            } else {
                out.extend_from_slice(body);
            }
        } else if page_cnt_ids.contains(&oid) {
            let mut replaced = false;
            if let (Some(st_pos), Some(end_st)) =
                (find_subslice(body, b"stream"), find_subslice_rev(body, b"endstream"))
            {
                let mut data_start = st_pos + 6;
                if body.get(data_start) == Some(&b'\r') {
                    data_start += 1;
                }
                if body.get(data_start) == Some(&b'\n') {
                    data_start += 1;
                }
                if end_st > data_start {
                    let mut raw_stream = &body[data_start..end_st];
                    while raw_stream.ends_with(b"\n") || raw_stream.ends_with(b"\r") {
                        raw_stream = &raw_stream[..raw_stream.len() - 1];
                    }
                    let is_flate = find_subslice(&body[..st_pos], b"/FlateDecode").is_some();
                    if let Some((compressed, true)) = rewrite_stream_with_ocg_markers_streaming(
                        raw_stream,
                        is_flate,
                        layer_names.len(),
                    ) {
                        out.extend_from_slice(
                            format!(
                                "<</Length {}/Filter/FlateDecode>>\nstream\n",
                                compressed.len()
                            )
                            .as_bytes(),
                        );
                        out.extend_from_slice(&compressed);
                        out.extend_from_slice(b"\nendstream");
                        replaced = true;
                    }
                }
            }
            if !replaced {
                out.extend_from_slice(body);
            }
        } else {
            // Untouched object (fonts, images, Form XObjects, Page dicts): copy verbatim!
            out.extend_from_slice(body);
        }
        out.extend_from_slice(b"\nendobj\n");
    }

    // Append new /Type /OCG indirect objects
    for (idx, name) in layer_names.iter().enumerate() {
        let oid = ocg_base_id + (idx as u32);
        if (oid as usize) < new_offsets.len() {
            new_offsets[oid as usize] = Some(out.len());
        }
        let hex_name = encode_pdf_utf16be_hex(name);
        out.extend_from_slice(
            format!("{oid} 0 obj\n<</Type/OCG/Name{hex_name}>>\nendobj\n").as_bytes(),
        );
    }

    // Write single clean xref table (0..new_size) with zero dead duplicate streams.
    let new_xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {new_size}\n").as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off_opt in new_offsets.iter().skip(1) {
        if let Some(off) = off_opt {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            out.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    out.extend_from_slice(
        format!(
            "trailer\n<</Size {new_size}/Root {root_id} 0 R{extra_trailer}>>\nstartxref\n{new_xref_pos}\n%%EOF\n"
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::Line;
    use acadrust::{DxfWriter, EntityType, Layer};

    #[test]
    fn test_pdf_export_injects_ocg_layer_tree() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dxf_p = std::env::temp_dir().join(format!("cadpeek_ocg_{ts}.dxf"));
        let pdf_p = std::env::temp_dir().join(format!("cadpeek_ocg_{ts}.pdf"));

        let mut doc = CadDocument::new();
        let _ = doc.layers.add(Layer::new("A-WALL"));
        let _ = doc.layers.add(Layer::new("A-AXIS"));

        let mut l1 = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
        l1.common.layer = "A-WALL".to_string();
        doc.add_entity(EntityType::Line(l1)).unwrap();

        let mut l2 = Line::from_coords(0.0, 50.0, 0.0, 100.0, 50.0, 0.0);
        l2.common.layer = "A-AXIS".to_string();
        doc.add_entity(EntityType::Line(l2)).unwrap();
        DxfWriter::new(&doc).write_to_file(&dxf_p).unwrap();

        let res = export_pdf_impl(
            dxf_p.to_str().unwrap(),
            pdf_p.to_str().unwrap(),
            "Model",
            false,
            "color",
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert!(res.ok && res.total_pages == 1);

        let bytes = fs::read(&pdf_p).unwrap();
        assert!(find_subslice(&bytes, b"/OCProperties").is_some(), "missing /OCProperties");
        assert!(find_subslice(&bytes, b"/Type/OCG").is_some(), "missing /Type/OCG");
        assert!(find_subslice(&bytes, b"/Properties<<").is_some(), "missing /Properties");
        assert!(find_subslice(&bytes, b"/Prev ").is_none(), "compact single-xref PDF must not keep dead incremental /Prev streams");
        assert!(find_subslice(&bytes, b"startxref").is_some(), "missing startxref");

        let _ = fs::remove_file(&dxf_p);
        let _ = fs::remove_file(&pdf_p);
    }

    #[test]
    fn test_pdf_export_preserves_solid_custom_and_subpixel_linetypes() {
        use acadrust::tables::linetype::LineTypeElement;
        use acadrust::tables::LineType;

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dxf_p = std::env::temp_dir().join(format!("cadpeek_lt_solid_{ts}.dxf"));
        let pdf_p = std::env::temp_dir().join(format!("cadpeek_lt_solid_{ts}.pdf"));

        let mut doc = CadDocument::new();
        // 1. Custom empty-element solid linetypes (including one whose name contains "dash")
        for nm in ["10010", "KM_SOLID", "CONTINOUS", "XREF$0${ half dash }"] {
            let _ = doc.line_types.add(LineType::new(nm));
        }
        // 2. All-non-negative custom solid linetypes (no negative pen-up gaps)
        let mut lt_pos = LineType::new("10421");
        lt_pos.elements = vec![
            LineTypeElement { length: 2.0, complex: None },
            LineTypeElement { length: 1e-11, complex: None },
        ];
        let _ = doc.line_types.add(lt_pos);
        let mut lt_line5 = LineType::new("LINE5");
        lt_line5.elements = vec![
            LineTypeElement { length: 10.0, complex: None },
            LineTypeElement { length: 0.0, complex: None },
            LineTypeElement { length: 10.0, complex: None },
        ];
        let _ = doc.line_types.add(lt_line5);
        // 3. Sub-pixel dashed linetype (visually solid ink in AutoCAD at full-sheet zoom)
        let mut lt_tiny = LineType::new("TINY_DASH");
        lt_tiny.elements = vec![
            LineTypeElement { length: 0.01, complex: None },
            LineTypeElement { length: -0.005, complex: None },
        ];
        let _ = doc.line_types.add(lt_tiny);
        // 4. Genuine visible dashed linetype
        let mut lt_dash = LineType::new("REAL_DASHED");
        lt_dash.elements = vec![
            LineTypeElement { length: 12.0, complex: None },
            LineTypeElement { length: -6.0, complex: None },
        ];
        let _ = doc.line_types.add(lt_dash);

        // Add 10 lines: 9 MUST be solid (no dash operator), ONLY the 10th ("REAL_DASHED") MUST be dashed
        let solid_names = [
            "Continuous",
            "10010",
            "KM_SOLID",
            "CONTINOUS",
            "XREF$0${ half dash }",
            "10421",
            "LINE5",
            "UNKNOWN_CUSTOM_LT",
            "TINY_DASH",
        ];
        for (i, &lt_name) in solid_names.iter().enumerate() {
            let y = (i as f64) * 20.0;
            let mut l = Line::from_coords(0.0, y, 0.0, 400.0, y, 0.0);
            l.common.linetype = lt_name.to_string();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }
        let mut l_dash = Line::from_coords(0.0, 200.0, 0.0, 400.0, 200.0, 0.0);
        l_dash.common.linetype = "REAL_DASHED".to_string();
        doc.add_entity(EntityType::Line(l_dash)).unwrap();

        DxfWriter::new(&doc).write_to_file(&dxf_p).unwrap();

        let res = export_pdf_impl(
            dxf_p.to_str().unwrap(),
            pdf_p.to_str().unwrap(),
            "Model",
            false,
            "color",
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert!(res.ok && res.total_pages == 1);

        // Decompress all PDF streams and count dash operator (`]0 d`) occurrences:
        // Note incremental OCG rewrite creates 2 copies (original + rewritten stream); count on last stream only.
        let bytes = fs::read(&pdf_p).unwrap();
        let mut dash_counts = Vec::new();
        let mut pos = 0usize;
        while let Some(s_off) = find_subslice(&bytes[pos..], b"stream") {
            let mut start = pos + s_off + 6;
            if bytes.get(start) == Some(&b'\r') {
                start += 1;
            }
            if bytes.get(start) == Some(&b'\n') {
                start += 1;
            }
            let Some(e_off) = find_subslice(&bytes[start..], b"endstream") else {
                break;
            };
            let raw = &bytes[start..start + e_off];
            let mut dec = flate2::read::ZlibDecoder::new(raw);
            let mut txt = String::new();
            if dec.read_to_string(&mut txt).is_ok() && txt.contains(" m ") {
                let d_ops = txt.matches("]0 d").count() + txt.matches("] 0 d").count();
                dash_counts.push(d_ops);
            }
            pos = start + e_off + 9;
        }
        let final_d_ops = *dash_counts.last().expect("expected at least one content stream");
        assert_eq!(
            final_d_ops, 1,
            "expected exactly 1 dashed stroke (REAL_DASHED) and 9 solid strokes, got {final_d_ops} dash ops"
        );

        let _ = fs::remove_file(&dxf_p);
        let _ = fs::remove_file(&pdf_p);
    }

    #[test]
    fn test_battle4_krilla_form_xobject_reuses_repeated_circles() {
        use acadrust::entities::{Circle, EntityType};
        use acadrust::types::Vector3;
        use acadrust::{CadDocument, DxfWriter};

        let dir = std::env::temp_dir().join(format!("cadpeek_pdf_xobj_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dxf_p = dir.join("circles_200.dxf");
        let pdf_p = dir.join("circles_200.pdf");

        let mut doc = CadDocument::new();
        for row in 0..10 {
            for col in 0..20 {
                let mut c = Circle::default();
                c.center = Vector3::new((col as f64) * 20.0, (row as f64) * 20.0, 0.0);
                c.radius = 5.0;
                doc.add_entity(EntityType::Circle(c)).unwrap();
            }
        }
        DxfWriter::new(&doc).write_to_file(&dxf_p).unwrap();

        let res = export_pdf_impl(
            dxf_p.to_str().unwrap(),
            pdf_p.to_str().unwrap(),
            "Model",
            false,
            "light",
            None,
            None,
            None,
            false,
        )
        .expect("export 200 circles pdf");
        assert!(res.ok && res.total_pages == 1);

        let bytes = fs::read(&pdf_p).unwrap();
        let has_form_xobj = find_subslice(&bytes, b"/Subtype/Form").is_some()
            || find_subslice(&bytes, b"/Subtype /Form").is_some();
        assert!(
            has_form_xobj,
            "PDF must emit krilla Form XObject (/Subtype/Form) for repeated circles (size={} bytes)",
            bytes.len()
        );
        assert!(
            bytes.len() < 16_384,
            "200 identical circles via Form XObject should stay compact (<16KB), got {} bytes",
            bytes.len()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_stage0_krilla496_unique_circles_avoid_form_xobject_overhead() {
        use acadrust::entities::{Circle, EntityType};
        use acadrust::types::Vector3;
        use acadrust::{CadDocument, DxfWriter};

        let dir = std::env::temp_dir().join(format!("cadpeek_pdf_uniq_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dxf_p = dir.join("unique_circles.dxf");
        let pdf_p = dir.join("unique_circles.pdf");

        let mut doc = CadDocument::new();
        for i in 0..5 {
            let mut c = Circle::default();
            c.center = Vector3::new((i as f64) * 40.0, 0.0, 0.0);
            c.radius = 5.0 + (i as f64) * 3.0;
            doc.add_entity(EntityType::Circle(c)).unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&dxf_p).unwrap();

        let res = export_pdf_impl(
            dxf_p.to_str().unwrap(),
            pdf_p.to_str().unwrap(),
            "Model",
            false,
            "light",
            None,
            None,
            None,
            false,
        )
        .expect("export unique circles pdf");
        assert!(res.ok && res.total_pages == 1);

        let bytes = fs::read(&pdf_p).unwrap();
        let has_form_xobj = find_subslice(&bytes, b"/Subtype/Form").is_some()
            || find_subslice(&bytes, b"/Subtype /Form").is_some();
        assert!(
            !has_form_xobj,
            "Unique circles (freq < 3) must NOT emit Form XObject (mitigates krilla #496 300KB ZlibEncoder overhead)"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_stage2_krilla_tiling_pattern_and_linear_gradient_hatch() {
        use acadrust::entities::hatch::{
            BoundaryEdge, BoundaryPath, GradientColorEntry, Hatch, HatchPattern, HatchPatternLine,
            LineEdge,
        };
        use acadrust::entities::EntityType;
        use acadrust::types::{Color, Vector2};
        use acadrust::{CadDocument, DxfWriter};

        let dir = std::env::temp_dir().join(format!("cadpeek_pdf_pat_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. Continuous 45-deg parallel hatch -> native PDF /PatternType 1 tiling pattern
        let dxf_pat = dir.join("hatch_pat.dxf");
        let pdf_pat = dir.join("hatch_pat.pdf");
        let mut doc = CadDocument::new();
        let mut h = Hatch::default();
        h.is_solid = false;
        h.pattern = HatchPattern {
            name: "ANSI31".to_string(),
            description: "45 deg lines".to_string(),
            lines: vec![HatchPatternLine {
                angle: std::f64::consts::FRAC_PI_4,
                base_point: Vector2::new(0.0, 0.0),
                offset: Vector2::new(-10.0, 10.0),
                dash_lengths: Vec::new(),
            }],
        };
        let mut bp = BoundaryPath::default();
        bp.edges = vec![
            BoundaryEdge::Line(LineEdge {
                start: Vector2::new(0.0, 0.0),
                end: Vector2::new(500.0, 0.0),
            }),
            BoundaryEdge::Line(LineEdge {
                start: Vector2::new(500.0, 0.0),
                end: Vector2::new(500.0, 500.0),
            }),
            BoundaryEdge::Line(LineEdge {
                start: Vector2::new(500.0, 500.0),
                end: Vector2::new(0.0, 500.0),
            }),
            BoundaryEdge::Line(LineEdge {
                start: Vector2::new(0.0, 500.0),
                end: Vector2::new(0.0, 0.0),
            }),
        ];
        h.paths.push(bp.clone());
        doc.add_entity(EntityType::Hatch(Box::new(h))).unwrap();
        DxfWriter::new(&doc).write_to_file(&dxf_pat).unwrap();

        let res_pat = export_pdf_impl(
            dxf_pat.to_str().unwrap(),
            pdf_pat.to_str().unwrap(),
            "Model",
            false,
            "light",
            None,
            None,
            None,
            false,
        )
        .expect("export hatch pattern pdf");
        assert!(res_pat.ok && res_pat.total_pages == 1);
        let bytes_pat = fs::read(&pdf_pat).unwrap();
        assert!(
            find_subslice(&bytes_pat, b"/PatternType 1").is_some(),
            "Vector HATCH must emit native krilla Tiling Pattern (/PatternType 1), size={} bytes",
            bytes_pat.len()
        );

        // 2. Gradient HATCH -> native PDF /ShadingType 2 linear gradient
        let dxf_grad = dir.join("hatch_grad.dxf");
        let pdf_grad = dir.join("hatch_grad.pdf");
        let mut doc2 = CadDocument::new();
        let mut hg = Hatch::default();
        hg.is_solid = true;
        hg.gradient_color.enabled = true;
        hg.gradient_color.angle = 0.0;
        hg.gradient_color.colors = vec![
            GradientColorEntry {
                value: 0.0,
                color: Color::from_rgb(255, 0, 0),
                book_name: None,
                color_name: None,
            },
            GradientColorEntry {
                value: 1.0,
                color: Color::from_rgb(0, 0, 255),
                book_name: None,
                color_name: None,
            },
        ];
        hg.paths.push(bp);
        doc2.add_entity(EntityType::Hatch(Box::new(hg))).unwrap();
        DxfWriter::new(&doc2).write_to_file(&dxf_grad).unwrap();

        let res_grad = export_pdf_impl(
            dxf_grad.to_str().unwrap(),
            pdf_grad.to_str().unwrap(),
            "Model",
            false,
            "light",
            None,
            None,
            None,
            false,
        )
        .expect("export gradient hatch pdf");
        assert!(res_grad.ok && res_grad.total_pages == 1);
        let bytes_grad = fs::read(&pdf_grad).unwrap();
        assert!(
            find_subslice(&bytes_grad, b"/ShadingType 2").is_some(),
            "Gradient HATCH must emit native krilla LinearGradient (/ShadingType 2), size={} bytes",
            bytes_grad.len()
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
