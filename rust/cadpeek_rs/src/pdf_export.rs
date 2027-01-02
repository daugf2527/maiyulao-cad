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

use crate::ctb::CtbMap;
use crate::lazy_font::LazyFont;
use crate::render::{
    load_cached_doc, merge_missing_glyphs,
    resolve_linetype_dash_vector, scan_ir_missing_glyphs, scalloped_revcloud_pts,
    LinetypeScaleCtx, MissingGlyphsReport, PaletteLut, TextPlacement, ThemeMode,
};
use crate::rich_ir::{
    normalize::{build_for_pdf, PdfPrimitives}, ClipRegion, PreparedLayout, RichBuildOptions, RichFillRule,
    RichPrimitive, RichSceneIR, StyleEntry,
};
use crate::{
    build_layer_states, collect_layouts, entity_can_show, layout_entities,
    resolve_active_layout, rot_xy,
};
use acadrust::CadDocument;
use krilla::color::rgb;
use krilla::destination::XyzDestination;
use krilla::geom::{PathBuilder, Point, Rect, Size, Transform};
use krilla::image::Image as KrillaImage;
use krilla::num::NormalizedF32;
use krilla::outline::{Outline, OutlineNode};
use krilla::page::PageSettings;
use krilla::paint::{
    Fill, FillRule, LineCap, LineJoin, LinearGradient, Pattern, RadialGradient, SpreadMethod, Stop,
    Stroke,
    StrokeDash,
};
use krilla::surface::Surface;
use krilla::text::{Font as KrillaFont, TextDirection};
use krilla::graphic::Graphic;
use krilla::Document;
use serde::Serialize;
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::path::Path;
use std::sync::Arc;

mod clip_run;
use clip_run::ClipRun;
mod curves_xobj;
mod geo_links;
mod frame_scale;
mod layers;
pub(crate) mod page_points;
use page_points::ClosedPoints;
mod plot;
mod publication;
mod shx_text;
use layers::Layers;
use plot::Plot;

/// Compatibility entry point. PDF fonts now belong to the cached OpenType face.
pub fn clear_krilla_font_cache() {
    crate::render::clear_typeface_cache();
}

#[derive(Serialize, Clone)]
pub struct PdfPageInfo {
    /// Millimetre translation to the lower-left page origin, before plotting.
    #[serde(skip)]
    pub(crate) model_offset: Option<[f64; 2]>,
    pub physical_plot: bool,
    pub layout: String,
    pub label: String,
    pub width_pt: f32,
    pub height_pt: f32,
    /// Model mm per paper mm from the export transform and the unit measure resolves:
    /// $INSUNITS, unless its physical-sanity rule reads a template header on a mm drawing.
    /// Pass as cad.importPdf's scale for this unchanged page. No survey calibration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_mm_per_paper_mm: Option<f64>,
    pub bbox: [f64; 4],
    pub visible_entities: usize,
    pub drawn_primitives: usize,
    pub text_drawn: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_glyphs: Option<MissingGlyphsReport>,
    #[serde(skip)]
    block_skips: crate::rich_ir::BlockSkips,
    #[serde(skip)]
    linetype_rep_limits: crate::rich_ir::linetype::RepLimitHits,
    #[serde(skip)]
    hatch_limits: crate::rich_ir::HatchLimits,
    #[serde(skip)]
    pub(crate) vp_mm_per_pt: Option<f64>,
    #[serde(skip)]
    wide_dash_fallbacks: crate::rich_ir::normalize::WideDashFallbacks,
    #[serde(skip)]
    ambiguous_frame_scale: bool,
    #[serde(skip)]
    detail_measures: Vec<frame_scale::ViewMeasure>,
    invalid_lineage: bool,
    /// Closed shapes whose area the page coordinates could not keep (#894).
    #[serde(skip)]
    pub(crate) lossy_closed_shapes: usize,
    #[serde(skip)]
    fill_fallbacks: usize,
    #[serde(skip)]
    pub(crate) geo_measure: Option<geo_links::PdfGeoMeasure>,
}

#[derive(Serialize, Clone)]
pub struct PdfExportOutcome {
    pub ok: bool,
    pub out_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    pub pages: Vec<PdfPageInfo>,
    pub total_pages: usize,
    /// Sheets that `--layout all` left out, because they have no visible content.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_layouts: Vec<String>,
    pub size_kb: f64,
    pub doc_cache_hit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_glyphs: Option<MissingGlyphsReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_source: Option<String>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
}

/// Top-level `bbox` matching `RenderOutcome::bbox`: exact page bbox for single-page PDFs,
/// union bbox when all pages share one coordinate space (split frames on one layout), or
/// `None` when pages span distinct layouts (`--layout all`, where per-page `pages[i].bbox`
/// carries each layout's coordinate extents).
fn summary_pdf_bbox(pages: &[PdfPageInfo]) -> Option<[f64; 4]> {
    let first = pages.first()?;
    if pages.len() == 1 {
        return Some(first.bbox);
    }
    if pages.iter().any(|p| p.layout != first.layout) {
        return None;
    }
    let mut b = first.bbox;
    for p in &pages[1..] {
        b[0] = b[0].min(p.bbox[0]);
        b[1] = b[1].min(p.bbox[1]);
        b[2] = b[2].max(p.bbox[2]);
        b[3] = b[3].max(p.bbox[3]);
    }
    Some(crate::round_bbox4_like_inspect(b))
}

#[derive(Clone, Copy)]
struct PdfViewport {
    lineweights: bool,
    to_scale: bool,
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
            lineweights: false,
            to_scale: false,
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

    /// Whether conservative text run bounds reach the page and the visible part of the
    /// text's own clip chain. A clip only hides text; viewers would still search and
    /// extract it, so text outside is never written (#1426).
    fn keeps_text_run(
        &self,
        clip: &crate::render::ClipChainCuller<'_, PdfViewport>,
        run: Option<tiny_skia::Rect>,
        clip_id: Option<u32>,
    ) -> bool {
        let Some(page) = tiny_skia::Rect::from_xywh(0., 0., self.width_pt, self.height_pt) else {
            return false;
        };
        run.and_then(|r| r.intersect(&page)).is_some_and(|r| clip.keeps_run(r, clip_id))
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

    /// A PDF has cubic paths. Use the model arc directly at page precision,
    /// keeping the sampled fallback for non-circular projections and clipping.
    fn circular_path(&self, arc: crate::transform::ProjectedArc) -> Option<(krilla::geom::Path, f64)> {
        let r = crate::scene_ir::projected_circle_radius(arc)? * self.scale;
        let (cx, cy) = self.world_to_pt_f64(arc.center.0, arc.center.1);
        let [l, t, right, bottom] = self.clip_rect();
        if !(r > 0. && cx - r >= l && cy - r >= t && cx + r <= right && cy + r <= bottom) {
            return None;
        }
        let (x, y) = arc.point(arc.start);
        let (x, y) = self.world_to_pt_f64(x, y);
        let start = (y - cy).atan2(x - cx);
        // Page Y grows down. A reflected insertion reverses the sweep again.
        let sweep = -arc.det().signum() * arc.sweep;
        let curve = kurbo::Arc::new((cx, cy), (r, r), start, sweep, 0.);
        // Join adjacent strokes on the same page grid. Only the two CAD
        // endpoints need to agree. Keep internal cubic controls at full precision.
        let (ex, ey) = arc.point(arc.start + arc.sweep);
        let end = self.world_to_pt_f64(ex, ey);
        let grid = self.stroke_points(&[(x, y), end]);
        let (sx, sy) = grid.at((x, y));
        let mut path = PathBuilder::new();
        path.move_to(sx, sy);
        let mut parts = curve.append_iter(1. / page_points::STEPS_PER_PT).peekable();
        while let Some(kurbo::PathEl::CurveTo(a, b, p)) = parts.next() {
            let (px, py) = if parts.peek().is_none() { grid.at(end) } else { (p.x as f32, p.y as f32) };
            path.cubic_to(a.x as f32, a.y as f32, b.x as f32, b.y as f32, px, py);
        }
        Some((path.finish()?, r * sweep.abs()))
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

/// Form XObject cache key for repeated vector symbols (`Circle` & `PointMarker`)
/// emitted via `krilla::Graphic` so identical symbols are serialized ONCE in the PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PdfGraphicKey {
    /// Solid circle centered at origin: `(radius_f32_bits, rgb, lw_f32_bits, alpha_u8)`
    SolidCircle(u32, (u8, u8, u8), u32, u8),
    /// Point crosshair marker centered at origin: `(rgb, alpha_u8)`
    PointCross((u8, u8, u8), u8),
    /// Repeated small stroke/fill polygon hashed at emitted f32 precision.
    RepeatedShape(u128),
}

/// PDF page space: points, y down, from the same mapping that places every primitive.
impl crate::render::ClipSpace for PdfViewport {
    #[inline]
    fn project(&self, wx: f64, wy: f64) -> (f64, f64) {
        self.world_to_pt_f64(wx, wy)
    }

    /// Half a default user-space unit (1/144 in, ISO 32000-1 8.3.2.3), the PDF counterpart
    /// of the raster half-pixel rule, so the text layer and `--labels-json` agree.
    #[inline]
    fn min_visible_extent(&self) -> f64 {
        0.5
    }
}

struct PdfEmitter<'a, 'b> {
    pens: Option<Vec<((u8, u8, u8), f32)>>,
    ir: &'a RichSceneIR,
    lut: &'a PaletteLut,
    vp: PdfViewport,
    surface: &'b mut Surface<'a>,
    font: Option<KrillaFont>,
    font_metrics: Option<&'a LazyFont>,
    fallback_fonts: &'a [(Arc<LazyFont>, KrillaFont)],
    shx_reg: Option<&'a cad_shx::ShxFontRegistry>,
    sheet_targets: &'a HashMap<String, usize>,
    current_page_idx: usize,
    pending_links: Vec<(Rect, usize, String)>,
    base_lw: f32,
    clip_paths: Vec<Option<(krilla::geom::Path, FillRule)>>,
    text_clip: crate::render::ClipChainCuller<'a, PdfViewport>,
    /// Pre-counted primitive occurrence frequencies (mitigates krilla #496:
    /// `ZlibEncoder::new` allocates 300KB per Form XObject stream, so we ONLY
    /// promote symbols occurring >= 3 times into a shared `krilla::Graphic`).
    graphic_freq: HashMap<PdfGraphicKey, usize>,
    graphic_cache: HashMap<PdfGraphicKey, Graphic>,
    drawn: usize,
    text_drawn: usize,
    lossy_closed_shapes: usize,
    fill_fallbacks: usize,
    layers: &'b mut Layers,
    current_ocg: Option<layers::Run>,
    clip_run: ClipRun,
}

/// Strongly-typed options for vector PDF export ([`export_pdf`]).
#[derive(Clone, Copy)]
pub struct PdfExportOpts<'a> {
    pub path: &'a str,
    pub out_path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox_opt: Option<(f64, f64, f64, f64)>,
    pub font_path: Option<&'a str>,
    pub ctb_path: Option<&'a str>,
    pub coord_grid: bool,
    pub layers: Option<&'a [String]>,
    pub physical: bool,
    pub stb_layers: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
    pub lines_merge: bool,
}

/// Strongly-typed options for pure-memory vector PDF export ([`export_pdf_to_vec`]).
#[derive(Clone, Copy)]
pub struct PdfExportMemOpts<'a> {
    pub path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox_opt: Option<(f64, f64, f64, f64)>,
    pub font_path: Option<&'a str>,
    pub ctb_path: Option<&'a str>,
    pub coord_grid: bool,
    pub layers: Option<&'a [String]>,
    pub physical: bool,
    pub stb_layers: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
}

impl<'a> From<&PdfExportOpts<'a>> for PdfExportMemOpts<'a> {
    fn from(opts: &PdfExportOpts<'a>) -> Self {
        Self {
            path: opts.path,
            layout: opts.layout,
            auto_rotate: opts.auto_rotate,
            theme: opts.theme,
            bbox_opt: opts.bbox_opt,
            font_path: opts.font_path,
            ctb_path: opts.ctb_path,
            coord_grid: opts.coord_grid,
            layers: opts.layers,
            physical: opts.physical,
            stb_layers: opts.stb_layers,
            shx_dir: opts.shx_dir,
        }
    }
}

/// Strongly-typed options for pure-memory revision-diff redline PDF export
/// ([`export_diff_redline_pdf_to_vec`]).
#[derive(Clone, Copy)]
pub struct RedlinePdfMemOpts<'a> {
    pub path_b: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub revcloud_boxes: &'a [(f64, f64, f64, f64, [u8; 3])],
    pub font_path: Option<&'a str>,
}

struct PdfEmitterInit<'a> {
    ir: &'a RichSceneIR,
    lut: &'a PaletteLut,
    vp: PdfViewport,
    font: Option<KrillaFont>,
    font_metrics: Option<&'a LazyFont>,
    fallback_fonts: &'a [(Arc<LazyFont>, KrillaFont)],
    shx_reg: Option<&'a cad_shx::ShxFontRegistry>,
    sheet_targets: &'a HashMap<String, usize>,
    current_page_idx: usize,
    base_lw: f32,
}

struct PdfPageRenderCtx<'a, 'doc> {
    doc: &'doc CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'doc>,
    label: &'a str,
    theme: ThemeMode,
    ctb: Option<&'a CtbMap>,
    bbox_opt: Option<(f64, f64, f64, f64)>,
    font: Option<KrillaFont>,
    font_scan: Option<(&'a LazyFont, &'a str)>,
    fallback_fonts: &'a [(Arc<LazyFont>, KrillaFont)],
    coord_grid: bool,
    revcloud_boxes: &'a [(f64, f64, f64, f64, [u8; 3])],
    layer_filter: Option<&'a std::collections::HashSet<String>>,
    plot: Option<&'a Plot>,
    shx_dir: Option<&'a str>,
    lines_merge: bool,
    sheet_targets: &'a HashMap<String, usize>,
    current_page_idx: usize,
    scale_bbox_opt: Option<(f64, f64, f64, f64)>,
    model_units: &'a ModelUnits<'doc>,
}

/// Millimetres per Model unit, resolved at most once per export (#1358).
struct ModelUnits<'doc> {
    doc: &'doc CadDocument,
    // A `Cell` keeps this free of drop glue, so the borrow of `doc` ends with its last use.
    mm: std::cell::Cell<Option<Option<f64>>>,
}

impl<'doc> ModelUnits<'doc> {
    fn new(doc: &'doc CadDocument) -> Self {
        Self { doc, mm: std::cell::Cell::new(None) }
    }

    /// The unit measure reports for the same drawing, so a page's `/Measure` agrees with it.
    fn mm(&self) -> Option<f64> {
        if let Some(mm) = self.mm.get() {
            return mm;
        }
        let header = crate::scene_ir::resolve_drawing_units(self.doc);
        // Only a header a template can fake needs the drawing's own evidence.
        // If scene building fails on a fakeable header (1/2/5/6), abstain instead of silently
        // emitting a potentially 25.4x-wrong `/Measure` dict.
        let mm = if crate::scale_consensus::header_may_be_fake_mm(header.insunits_code) {
            crate::doc_loader::request_or_build_unrotated_scene(self.doc, "Model")
                .ok()
                .and_then(|scene| scene.model_unit_mm())
        } else {
            header.to_mm
        };
        self.mm.set(Some(mm));
        mm
    }
}

impl<'a, 'b> PdfEmitter<'a, 'b> {
    fn count_graphic_freqs(
        ir: &RichSceneIR,
        lut: &PaletteLut,
        vp: PdfViewport,
        pens: Option<&[((u8, u8, u8), f32)]>,
        base_lw: f32,
    ) -> HashMap<PdfGraphicKey, usize> {
        let mut graphic_freq: HashMap<PdfGraphicKey, usize> = HashMap::new();
        let cr = vp.clip_rect();
        for prim in &ir.primitives {
            let Some(style) = ir.styles.get(prim.style_id()) else {
                continue;
            };
            let pen = pens.map(|v| v[prim.style_id().0 as usize]);
            let alpha_u8 = style.alpha;
            match prim {
                RichPrimitive::Circle { center, radius, width_mul, force_solid, .. } => {
                    let r_pt = radius.abs() * vp.scale;
                    if !r_pt.is_finite() || r_pt <= 0.0 {
                        continue;
                    }
                    let (rgb_col, w) = pen.unwrap_or_else(|| {
                        (
                            lut.resolve_resolved(style.color),
                            (base_lw * lut.effective_lw_mul(style) * *width_mul).max(0.35),
                        )
                    });
                    let (cx, cy) = vp.world_to_pt_f64(center[0], center[1]);
                    let is_solid = *force_solid || resolve_linetype_dash_vector(&LinetypeScaleCtx {
                        linetypes: &ir.linetypes, lt_lower: style.linetype_name.as_str(),
                        world_lt_scale: style.world_lt_scale(), pt_per_world_unit: vp.scale,
                        stroke_width_pt: w, path_len_pt: TAU * r_pt,
                        paper_space_linetype_scaling: ir.paper_space_linetype_scaling,
                        measurement_metric: ir.measurement_metric, fallback_scale: 0.68,
                    }).is_none();
                    if is_solid && cx - r_pt >= cr[0] && cx + r_pt <= cr[2] && cy - r_pt >= cr[1] && cy + r_pt <= cr[3] {
                        let key = PdfGraphicKey::SolidCircle(
                            (r_pt as f32).to_bits(),
                            rgb_col,
                            w.to_bits(),
                            alpha_u8,
                        );
                        *graphic_freq.entry(key).or_insert(0) += 1;
                    }
                }
                RichPrimitive::PointMarker { .. } => {
                    let rgb_col = pen.map_or_else(|| lut.resolve_resolved(style.color), |p| p.0);
                    *graphic_freq.entry(PdfGraphicKey::PointCross(rgb_col, alpha_u8)).or_insert(0) += 1;
                }
                RichPrimitive::StrokePolyline {
                    pts, closed, width_mul, constant_width_world, force_solid, explicit_dash_px, bezier_cubics, ..
                } if bezier_cubics.is_none() && explicit_dash_px.is_none() && *constant_width_world == 0.0 => {
                    let eff_base = base_lw * lut.effective_lw_mul(style);
                    let (rgb_col, w) = pen.unwrap_or_else(|| (lut.resolve_resolved(style.color), (eff_base * *width_mul).max(0.35)));
                    let plen = cad_kernel::geom2d::polyline_perimeter(pts, *closed) * vp.scale;
                    let is_solid = *force_solid || resolve_linetype_dash_vector(&LinetypeScaleCtx {
                        linetypes: &ir.linetypes, lt_lower: style.linetype_name.as_str(),
                        world_lt_scale: style.world_lt_scale(), pt_per_world_unit: vp.scale,
                        stroke_width_pt: w, path_len_pt: plen,
                        paper_space_linetype_scaling: ir.paper_space_linetype_scaling,
                        measurement_metric: ir.measurement_metric, fallback_scale: 0.68,
                    }).is_none();
                    if is_solid {
                        let spec = curves_xobj::ShapeXObjSpec {
                            is_fill: false, fill_rule: FillRule::NonZero, closed: *closed,
                            rgb_col, width_pt: w, alpha_u8,
                        };
                        if let Some((key, _, _)) = curves_xobj::shape_xobject_key(&vp, pts, &spec) {
                            *graphic_freq.entry(key).or_insert(0) += 1;
                        }
                    }
                }
                RichPrimitive::FilledContours {
                    contours, fill_rule, use_fill_palette, alpha_override, gradient, ..
                } if gradient.is_none() && contours.len() == 1 => {
                    let rgb_col = if *use_fill_palette {
                        pen.map_or_else(|| lut.resolve_fill_resolved(style.color), |p| p.0)
                    } else {
                        pen.map_or_else(|| lut.resolve_resolved(style.color), |p| p.0)
                    };
                    let kr = match fill_rule { RichFillRule::EvenOdd => FillRule::EvenOdd, RichFillRule::Winding => FillRule::NonZero };
                    let spec = curves_xobj::ShapeXObjSpec {
                        is_fill: true, fill_rule: kr, closed: true, rgb_col, width_pt: 0.0, alpha_u8: alpha_override.unwrap_or(alpha_u8),
                    };
                    if let Some((key, _, _)) = curves_xobj::shape_xobject_key(&vp, &contours[0], &spec) {
                        *graphic_freq.entry(key).or_insert(0) += 1;
                    }
                }
                _ => {}
            }
        }
        graphic_freq
    }

    fn new(
        init: PdfEmitterInit<'a>,
        surface: &'b mut Surface<'a>,
        layers: &'b mut Layers,
        plot: Option<&Plot>,
    ) -> Self {
        let PdfEmitterInit {
            ir, lut, vp, font, font_metrics, fallback_fonts, shx_reg, sheet_targets, current_page_idx, base_lw,
        } = init;
        let pens = plot.map(|p| ir.styles.iter().map(|s| p.pen(s, vp.lineweights, lut.theme == ThemeMode::Bw)).collect::<Vec<_>>());
        let clip_paths = ir.clips.iter().map(|reg| vp.build_clip_path(reg)).collect();
        let graphic_freq = Self::count_graphic_freqs(ir, lut, vp, pens.as_deref(), base_lw);
        Self {
            pens, ir, lut, vp, surface, font, font_metrics, fallback_fonts, shx_reg, sheet_targets, current_page_idx,
            pending_links: Vec::new(), base_lw, clip_paths, graphic_freq, graphic_cache: HashMap::new(),
            text_clip: crate::render::ClipChainCuller::new(vp, &ir.clips),
            drawn: 0, text_drawn: 0, lossy_closed_shapes: 0, fill_fallbacks: 0, layers, current_ocg: None,
            clip_run: ClipRun::default(),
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
            (r_pt as f32).to_bits(),
            rgb_col,
            w.to_bits(),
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
                    width: w,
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

    fn switch_ocg_layer(&mut self, layer_name: &str, origin: Option<cad_kernel::origin::PaintOrigin>) {
        use krilla::tagging::{Artifact, ArtifactType, ContentTag};
        let idx = layers::Run { layer: self.layers.index(layer_name), origin };
        if self.current_ocg != Some(idx) {
            self.close_ocg_layer();
            self.layers.record(idx);
            // Use a real marked-content pair, never a path or coordinates.
            // This wrapper also encloses Do calls to nested, shared Form XObjects.
            self.surface.start_tagged(ContentTag::Artifact(
                Artifact::with_kind(ArtifactType::Other),
            ));
            self.current_ocg = Some(idx);
        }
    }

    fn close_ocg_layer(&mut self) {
        if self.current_ocg.take().is_some() {
            self.surface.end_tagged();
        }
    }

    fn push_clip_chain(&mut self, clip_id: Option<u32>) -> usize {
        let mut pushed = 0usize;
        for id in crate::rich_ir::clip_chain(&self.ir.clips, clip_id) {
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
        let arr = resolve_linetype_dash_vector(&LinetypeScaleCtx {
            linetypes: &self.ir.linetypes,
            lt_lower: style.linetype_name.as_str(),
            world_lt_scale: style.world_lt_scale(),
            pt_per_world_unit: self.vp.scale,
            stroke_width_pt,
            path_len_pt,
            paper_space_linetype_scaling: self.ir.paper_space_linetype_scaling,
            measurement_metric: self.ir.measurement_metric,
            fallback_scale: 0.68,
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
        rgb_col: (u8, u8, u8),
        width: f32,
        alpha: f32,
        dash: Option<StrokeDash>,
    ) {
        let stroke = self.pen(rgb_col, width, alpha, dash);
        self.paint_stroke(path, stroke);
    }

    fn paint_stroke(&mut self, path: &krilla::geom::Path, stroke: Stroke) {
        self.surface.set_fill(None);
        self.surface.set_stroke(Some(stroke));
        self.surface.draw_path(path);
        self.drawn += 1;
    }

    /// Stroke a closed shape whose points may be in a frame of their own, and count it when the
    /// page could not keep its area.
    fn paint_closed_stroke(
        &mut self,
        path: &krilla::geom::Path,
        stroke: Stroke,
        transform: Option<Transform>,
        keeps_area: bool,
    ) {
        if let Some(t) = transform {
            self.surface.push_transform(&t);
        }
        self.paint_stroke(path, stroke);
        if transform.is_some() {
            self.surface.pop();
        }
        self.lossy_closed_shapes += usize::from(!keeps_area);
    }

    fn pen(&self, rgb_col: (u8, u8, u8), width: f32, alpha: f32, dash: Option<StrokeDash>) -> Stroke {
        let cap = if dash.is_some() {
            LineCap::Butt
        } else {
            LineCap::Round
        };
        Stroke {
            paint: rgb::Color::new(rgb_col.0, rgb_col.1, rgb_col.2).into(),
            width: if self.pens.is_some() {
                width
            } else {
                width.max(0.35)
            },
            miter_limit: 4.0,
            line_cap: cap,
            line_join: LineJoin::Round,
            opacity: NormalizedF32::new(alpha.clamp(0.02, 1.0)).unwrap_or(NormalizedF32::ONE),
            dash,
        }
    }

    fn geometric_pen(&self, color: (u8, u8, u8), width_world: f64, alpha: f32) -> Stroke {
        // CAD uses physical width, butt caps and an angle cutoff. ISO 32000-1
        // section 8.4.3.5 specifies the equivalent miter ratio for PDF.
        let width = (width_world * self.vp.scale) as f32;
        Stroke {
            width,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: (crate::hatch_table::VERTEX_WIDTH_MITER_ANGLE / 2.0).sin().recip() as f32,
            ..self.pen(color, width, alpha, None)
        }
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

    fn record_callout_link(
        &mut self,
        placement: &TextPlacement<'_>,
        cleaned: &str,
        width_pt: f32,
        font_pt: f32,
    ) {
        if self.sheet_targets.is_empty() || self.pending_links.len() >= geo_links::MAX_LINKS_PER_PAGE
        {
            return;
        }
        let total_rot = if self.vp.do_rot {
            placement.rot_rad + self.vp.sin_a.atan2(self.vp.cos_a)
        } else {
            placement.rot_rad
        };
        if (total_rot.to_degrees() as f32).abs() > 0.5 || font_pt <= 0.0 || !font_pt.is_finite() {
            return;
        }
        let Some((target_idx, tok_label)) =
            geo_links::match_sheet_callout(cleaned, self.sheet_targets, self.current_page_idx)
        else {
            return;
        };
        let (x, y) = self
            .vp
            .world_to_pt_f64(placement.anchor_world[0], placement.anchor_world[1]);
        let (x, y) = (x as f32, y as f32);
        let wf = crate::rich_ir::text_layout::horizontal_scale(placement.width_factor);
        let lx = x - width_pt * placement.align_x;
        let ly = y + font_pt * 0.85 * placement.align_y;
        let Some(page) = tiny_skia::Rect::from_xywh(0., 0., self.vp.width_pt, self.vp.height_pt)
        else {
            return;
        };
        if crate::rich_ir::text_layout::run_bounds(
            (x, y),
            width_pt * wf,
            font_pt,
            (placement.align_x, placement.align_y),
            0.0,
            font_pt * wf.max(1.0),
        )
        .and_then(|r| r.intersect(&page))
        .is_none()
        {
            return;
        }
        if let Some(rect) = Rect::from_xywh(
            lx.clamp(0.0, self.vp.width_pt - 1.0),
            (ly - font_pt * 0.85).clamp(0.0, self.vp.height_pt - 1.0),
            (width_pt * wf).max(4.0).min(self.vp.width_pt),
            (font_pt * 1.05).max(4.0).min(self.vp.height_pt),
        ) {
            self.pending_links.push((rect, target_idx, tok_label));
        }
    }

    fn draw_text_line(
        &mut self,
        placement: &TextPlacement<'_>,
        rgb_col: (u8, u8, u8),
        clip_id: Option<u32>,
    ) {
        let TextPlacement {
            text,
            anchor_world,
            height_world,
            rot_rad,
            width_factor,
            align_x: h_align,
            align_y: v_align,
            underlined,
            ..
        } = *placement;
        let expanded: String = crate::render::expand_single_line_tabs(text, 512)
            .into_iter()
            .collect();
        let cleaned = expanded.as_str();
        if cleaned.is_empty() {
            return;
        }
        let chain = shx_text::PdfFontChain {
            primary: self.font_metrics.zip(self.font.as_ref()),
            fallbacks: self.fallback_fonts,
        };
        let opacity = NormalizedF32::new(f32::from(placement.alpha) / 255.0)
            .unwrap_or(NormalizedF32::ONE);
        if let Some(shx_reg) = self.shx_reg {
            let stroke_w_pt = if self.pens.is_some() {
                (self.base_lw * 0.80).max(0.14)
            } else {
                (self.base_lw * 0.80).max(0.35)
            };
            let ctx = shx_text::ShxPdfCtx {
                shx_reg,
                chain: &chain,
                vp: self.vp,
                rgb_col,
                stroke_w_pt,
                opacity,
                text_clip: &self.text_clip,
                clip_id,
            };
            if let Some(drawn) = shx_text::try_emit_pdfshx2(self.surface, placement, cleaned, &ctx) {
                if !drawn {
                    return;
                }
                let font_pt = (height_world.abs()
                    * self.vp.scale
                    * chain.em_per_cap_height()) as f32;
                let w_pt = chain
                    .line_width_pt(cleaned, font_pt)
                    .max((height_world.abs() * self.vp.scale) as f32);
                self.record_callout_link(placement, cleaned, w_pt, font_pt);
                self.text_drawn += 1;
                self.drawn += 1;
                return;
            }
        }
        if chain.primary.is_none() && chain.fallbacks.is_empty() {
            return;
        }
        let wf = crate::rich_ir::text_layout::horizontal_scale(width_factor);
        let font_pt = (height_world.abs() * self.vp.scale * chain.em_per_cap_height()) as f32;
        if font_pt <= 0.0 || !font_pt.is_finite() {
            return;
        }
        let (x, y) = self.vp.world_to_pt_f64(anchor_world[0], anchor_world[1]);
        let (x, y) = (x as f32, y as f32);
        let total_rot = if self.vp.do_rot {
            rot_rad + self.vp.sin_a.atan2(self.vp.cos_a)
        } else {
            rot_rad
        };
        let deg_y_down = -(total_rot.to_degrees() as f32);
        let needs_rot = deg_y_down.abs() > 0.5;
        let needs_scale = (wf - 1.0).abs() > f32::EPSILON;
        let lw_est = chain.line_width_pt(cleaned, font_pt);
        let run = crate::rich_ir::text_layout::run_bounds(
            (x, y), lw_est * wf, font_pt, (h_align, v_align),
            if needs_rot { deg_y_down } else { 0. }, font_pt * wf.max(1.),
        );
        if !self.vp.keeps_text_run(&self.text_clip, run, clip_id) {
            return;
        }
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
            opacity,
            rule: FillRule::NonZero,
        }));
        let ly = y + font_pt * 0.85 * v_align;
        let lx = x - lw_est * h_align;
        chain.draw_runs(self.surface, (lx, ly), font_pt, cleaned);
        self.record_callout_link(placement, cleaned, lw_est, font_pt);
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
                    opacity,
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
        pen: Stroke,
    ) {
        if pts.len() < 2 {
            return;
        }
        let clip_rect = self.vp.clip_rect();
        crate::fidelity_ext::for_each_polyline_chunk(pts, closed, crate::fidelity_ext::DEFAULT_POLYLINE_CHUNK_SIZE, |chunk, chunk_closed| {
            let raw: Vec<(f64, f64)> = chunk
                .iter()
                .map(|p| self.vp.world_to_pt_f64(p[0], p[1]))
                .filter(|&(x, y)| x.is_finite() && y.is_finite())
                .collect();
            // A closed polyline keeps its area, like a fill (#894).
            let ClosedPoints { points, keeps_area } = if chunk_closed {
                self.vp.closed_polyline_points(&raw)
            } else {
                ClosedPoints { points: self.vp.stroke_points(&raw), keeps_area: true }
            };
            let mut pb = PathBuilder::new();
            crate::render::for_each_clipped_run(&raw, chunk_closed, clip_rect, |run, keep_closed| {
                points.add(&mut pb, run);
                if keep_closed {
                    pb.close();
                }
            });
            if let Some(path) = pb.finish() {
                self.paint_closed_stroke(&path, pen.clone(), points.transform(), keeps_area);
            }
        });
    }

    fn emit_raster_quad(
        &mut self,
        spec: &crate::rich_ir::raster_vpclip::RasterQuadSpec,
        decoded: &crate::rich_ir::raster_vpclip::DecodedRasterImage,
    ) {
        let Some([a, ky, kx, d, tl_px, tl_py]) =
            spec.placement_f32(decoded, |x, y| self.vp.world_to_pt_f64(x, y))
        else {
            return;
        };
        let Some(size) = Size::from_wh(decoded.width as f32, decoded.height as f32) else {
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
            if poly.len() >= 3 {
                let region = ClipRegion {
                    polygon_world: poly.to_vec(), inverted: spec.clip_inverted, parent_clip: None,
                };
                if let Some((cpath, rule)) = self.vp.build_clip_path(&region) {
                    self.surface.push_clip_path(&cpath, &rule);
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

    fn try_emit_shape_xobj(&mut self, pts: &[[f64; 2]], spec: &curves_xobj::ShapeXObjSpec) -> bool {
        let Some(ko) = curves_xobj::shape_xobject_key(&self.vp, pts, spec) else {
            return false;
        };
        if self.graphic_freq.get(&ko.0).copied().unwrap_or(0) < curves_xobj::MIN_SHAPE_XOBJECT_REUSE {
            return false;
        }
        if curves_xobj::emit_cached_shape(self.surface, &mut self.graphic_cache, ko, spec, self.pens.is_some()) {
            self.drawn += 1;
            return true;
        }
        false
    }

    fn emit_stroke_polyline(&mut self, pdf: &PdfPrimitives, index: usize, prim: &RichPrimitive, style: &StyleEntry) {
        let pen = self.pens.as_ref().map(|v| v[prim.style_id().0 as usize]);
        let rgb_col = pen.map_or_else(|| self.lut.resolve_resolved(style.color), |p| p.0);
        let base_lw = self.base_lw * self.lut.effective_lw_mul(style);
        let stroke = |mul: f32| pen.map_or_else(|| (base_lw * mul).max(0.35), |p| p.1);
        let alpha_f = (style.alpha as f32) / 255.0;
        let RichPrimitive::StrokePolyline {
            pts,
            closed,
            width_mul,
            constant_width_world,
            force_solid,
            explicit_dash_px,
            bezier_cubics,
            ..
        } = prim else { return };
        if *constant_width_world > 0.0 && pdf.geometric_strokes.binary_search(&index).is_ok() {
            let pen = self.geometric_pen(rgb_col, *constant_width_world, alpha_f);
            self.emit_polyline(pts, *closed, pen);
        } else {
            let lineweight = stroke(*width_mul);
            let w = if *constant_width_world > 1e-6 {
                let world = (*constant_width_world * self.vp.scale) as f32;
                if pen.is_some() {
                    world
                } else {
                    let max_pt = self.vp.width_pt.max(self.vp.height_pt).max(4.0);
                    world.clamp(base_lw, max_pt)
                }
            } else {
                lineweight
            };
            let arc = pdf.arcs.binary_search_by_key(&index, |entry| entry.0).ok()
                .and_then(|i| self.vp.circular_path(pdf.arcs[i].1));
            let length = arc.as_ref().map_or_else(
                || cad_kernel::geom2d::polyline_perimeter(pts, *closed) * self.vp.scale,
                |(_, length)| *length,
            );
            // A dashed pen uses butt caps, so a polyline width never closes a
            // gap. Judge gaps by the lineweight, as PNG and SVG do (#1046).
            let dash = self.resolve_dash(
                style,
                *force_solid,
                *explicit_dash_px,
                lineweight,
                length,
            );
            if let Some((path, _)) = arc {
                self.stroke_path(&path, rgb_col, w, alpha_f, dash);
            } else if let Some(curves) = bezier_cubics.as_deref()
                .and_then(|cubics| curves_xobj::build_cubics_path(&self.vp, cubics))
            {
                let pen = self.pen(rgb_col, w, alpha_f, dash);
                self.paint_closed_stroke(&curves.path, pen, curves.transform, curves.keeps_area);
            } else if !(dash.is_none() && explicit_dash_px.is_none()
                && *constant_width_world == 0.0 && bezier_cubics.is_none()
                && self.try_emit_shape_xobj(pts, &curves_xobj::ShapeXObjSpec {
                    is_fill: false, fill_rule: FillRule::NonZero, closed: *closed,
                    rgb_col, width_pt: w, alpha_u8: style.alpha,
                }))
            {
                self.emit_polyline(pts, *closed, self.pen(rgb_col, w, alpha_f, dash));
            }
        }
    }

    fn emit_all(&mut self, pdf: &PdfPrimitives) {
        let bg_rgb = match self.lut.theme {
            ThemeMode::Dark => (20, 24, 30),
            ThemeMode::Light | ThemeMode::Bw => (255, 255, 255),
        };
        for (index, prim) in self.ir.primitives.iter().enumerate() {
            let Some(style) = self.ir.styles.get(prim.style_id()) else {
                continue;
            };
            self.enter_clip_run(prim.clip_id());
            if self.layers.enabled() {
                self.switch_ocg_layer(&style.layer_name, pdf.origin(index));
            }
            let pen = self.pens.as_ref().map(|v| v[prim.style_id().0 as usize]);
            let rgb_col = pen.map_or_else(|| self.lut.resolve_resolved(style.color), |p| p.0);
            let base_lw = self.base_lw * self.lut.effective_lw_mul(style);
            let stroke = |mul: f32| pen.map_or_else(|| (base_lw * mul).max(0.35), |p| p.1);
            let alpha_f = (style.alpha as f32) / 255.0;

            match prim {
                RichPrimitive::StrokePolyline { .. } => self.emit_stroke_polyline(pdf, index, prim, style),
                RichPrimitive::Circle {
                    center,
                    radius,
                    width_mul,
                    force_solid,
                    ..
                } => {
                    let r = radius.abs();
                    let r_pt = r * self.vp.scale;
                    if r_pt.is_finite() && r_pt > 0.0 {
                        let w = stroke(*width_mul);
                        let dash = self.resolve_dash(style, *force_solid, None, w, TAU * r_pt);
                        let (cx_f64, cy_f64) = self.vp.world_to_pt_f64(center[0], center[1]);
                        let cr = self.vp.clip_rect();
                        let fully_in_page = dash.is_none()
                            && cx_f64 - r_pt >= cr[0]
                            && cx_f64 + r_pt <= cr[2]
                            && cy_f64 - r_pt >= cr[1]
                            && cy_f64 + r_pt <= cr[3];
                        let intersects_page = cx_f64 + r_pt >= cr[0]
                            && cx_f64 - r_pt <= cr[2]
                            && cy_f64 + r_pt >= cr[1]
                            && cy_f64 - r_pt <= cr[3];
                        if fully_in_page {
                            self.emit_cached_solid_circle(
                                cx_f64 as f32,
                                cy_f64 as f32,
                                r_pt,
                                rgb_col,
                                w,
                                alpha_f,
                            );
                        } else if intersects_page {
                            if let Some(path) = Self::build_bezier_circle_path(cx_f64 as f32, cy_f64 as f32, r_pt as f32) {
                                self.stroke_path(&path, rgb_col, w, alpha_f, dash);
                            }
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
                    let w = stroke(*width_mul);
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
                            self.vp.fill_points(&clipped).add(&mut bpb, &clipped);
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
                                            width: w,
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
                                // then reduce translation modulo tile period `sp` in rotated basis IN F64
                                // before casting to f32 so far-from-origin coordinates (e.g. UTM) never lose
                                // phase precision (#5.22).
                                let ca64 = ca as f64;
                                let sa64 = sa as f64;
                                let sp64 = sp as f64;
                                let raw_tx = ox_pt + sa64 * (sp64 * 0.5);
                                let raw_ty = oy_pt - ca64 * (sp64 * 0.5);
                                let (tx, ty) = if sp64 > 1e-4 {
                                    let u = (raw_tx * ca64 + raw_ty * sa64).rem_euclid(sp64);
                                    let v = (-raw_tx * sa64 + raw_ty * ca64).rem_euclid(sp64);
                                    ((u * ca64 - v * sa64) as f32, (u * sa64 + v * ca64) as f32)
                                } else {
                                    (raw_tx as f32, raw_ty as f32)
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
                            let mut ends = Vec::with_capacity(chunk.len() * 2);
                            for &(a, b) in chunk {
                                let p0 = self.vp.world_to_pt_f64(a[0], a[1]);
                                let p1 = self.vp.world_to_pt_f64(b[0], b[1]);
                                if let Some((c0, c1)) =
                                    crate::render::clip_segment_f64(p0, p1, clip_rect)
                                {
                                    ends.extend([c0, c1]);
                                }
                            }
                            let points = self.vp.stroke_points(&ends);
                            let mut pb = PathBuilder::new();
                            for segment in ends.chunks_exact(2) {
                                points.add(&mut pb, segment);
                            }
                            if let Some(path) = pb.finish() {
                                self.stroke_path(&path, rgb_col, w, alpha_f, dash.clone());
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
                    let rings = crate::rich_ir::paint_fill_rings(
                        contours, prim.canonical_geometry(), &mut self.fill_fallbacks,
                    );
                    let contours = rings.as_ref();
                    let rgb_col = if *use_fill_palette {
                        pen.map_or_else(|| self.lut.resolve_fill_resolved(style.color), |p| p.0)
                    } else {
                        rgb_col
                    };
                    let eff_alpha = alpha_override
                        .map(|a| (a as f32) / 255.0)
                        .unwrap_or(alpha_f);
                    let kr = match fill_rule {
                        RichFillRule::EvenOdd => FillRule::EvenOdd,
                        RichFillRule::Winding => FillRule::NonZero,
                    };
                    if gradient.is_none() && contours.len() == 1
                        && self.try_emit_shape_xobj(&contours[0], &curves_xobj::ShapeXObjSpec {
                            is_fill: true, fill_rule: kr, closed: true,
                            rgb_col, width_pt: 0.0, alpha_u8: alpha_override.unwrap_or(style.alpha),
                        })
                    {
                        continue;
                    }
                    let clip_rect = self.vp.clip_rect();
                    let mut pb = PathBuilder::new();
                    let mut rings = Vec::with_capacity(contours.len());
                    let (mut gx0, mut gy0, mut gx1, mut gy1) =
                        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
                    for ring in contours {
                        if ring.len() < 3 {
                            continue;
                        }
                        let raw: Vec<(f64, f64)> = ring
                            .iter()
                            .map(|p| self.vp.world_to_pt_f64(p[0], p[1]))
                            .collect();
                        let clipped = crate::render::clip_polygon_f64(&raw, clip_rect);
                        if clipped.len() < 3 {
                            continue;
                        }
                        for &(px, py) in clipped.iter() {
                            gx0 = gx0.min(px as f32);
                            gy0 = gy0.min(py as f32);
                            gx1 = gx1.max(px as f32);
                            gy1 = gy1.max(py as f32);
                        }
                        rings.push(match clipped {
                            std::borrow::Cow::Borrowed(_) => raw,
                            std::borrow::Cow::Owned(points) => points,
                        });
                    }
                    if !rings.is_empty() {
                        let ClosedPoints { points, keeps_area } = self.vp.compound_fill(&rings);
                        for ring in &rings {
                            points.add(&mut pb, ring);
                            pb.close();
                        }
                        if let Some(path) = pb.finish() {
                            self.lossy_closed_shapes += usize::from(!keeps_area);
                            if let Some(transform) = points.transform() {
                                self.surface.push_transform(&transform);
                            }
                            if let Some(g) = gradient {
                                if gx0 < gx1 && gy0 < gy1 {
                                    let rot_extra = if self.vp.do_rot {
                                        self.vp.sin_a.atan2(self.vp.cos_a)
                                    } else {
                                        0.0
                                    };
                                    let stops: Vec<Stop> = g
                                        .effective_stops()
                                        .into_iter()
                                        .map(|(pos, col)| {
                                            let c = self.lut.resolve_fill_resolved(col);
                                            Stop {
                                                offset: NormalizedF32::new(pos)
                                                    .unwrap_or(NormalizedF32::ZERO),
                                                color: rgb::Color::new(c.0, c.1, c.2).into(),
                                                opacity: NormalizedF32::ONE,
                                            }
                                        })
                                        .collect();
                                    let cx = (gx0 + gx1) * 0.5;
                                    let cy = (gy0 + gy1) * 0.5;
                                    let half = (((gx1 - gx0) * 0.5).hypot((gy1 - gy0) * 0.5)).max(1.0);
                                    let paint = if g.kind.is_radial() {
                                        RadialGradient {
                                            fx: cx,
                                            fy: cy,
                                            fr: 0.0,
                                            cx,
                                            cy,
                                            cr: half,
                                            transform: points.transform().and_then(|t| t.invert()).unwrap_or_default(),
                                            spread_method: SpreadMethod::Pad,
                                            stops,
                                            anti_alias: true,
                                        }
                                        .into()
                                    } else {
                                        let ang_pdf = -(g.angle_rad + rot_extra);
                                        let dx = (ang_pdf.cos() as f32) * half;
                                        let dy = (ang_pdf.sin() as f32) * half;
                                        LinearGradient {
                                            x1: cx - dx,
                                            y1: cy - dy,
                                            x2: cx + dx,
                                            y2: cy + dy,
                                            transform: points.transform().and_then(|t| t.invert()).unwrap_or_default(),
                                            spread_method: SpreadMethod::Pad,
                                            stops,
                                            anti_alias: true,
                                        }
                                        .into()
                                    };
                                    self.surface.set_stroke(None);
                                    self.surface.set_fill(Some(Fill {
                                        paint,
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
                            if points.transform().is_some() {
                                self.surface.pop();
                            }
                        } else {
                            self.lossy_closed_shapes += 1;
                        }
                    }
                }
                RichPrimitive::WipeoutMask { polygon, .. } => {
                    let canonical_rings = prim
                        .canonical_geometry()
                        .map(|geometry| cad_kernel::canonical_fill_rings(&geometry));
                    let polygon = canonical_rings
                        .as_deref()
                        .and_then(|rings| rings.first())
                        .map_or(polygon.as_slice(), Vec::as_slice);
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
                    let (cx, cy) = self.vp.world_to_pt(pos[0], pos[1]);
                    self.emit_cached_point_marker(cx, cy, rgb_col, alpha_f);
                }
                RichPrimitive::PositionedText(pt_data) => {
                    let placement = TextPlacement::from_rich(pt_data.as_ref(), style.alpha);
                    self.draw_text_line(&placement, rgb_col, pt_data.clip_id);
                }
            }
        }
        self.close_ocg_layer();
        self.leave_clip_run();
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

/// An unused sheet still has its own viewport. An INSERT on an OFF layer can show its children.
fn shows_only_viewports(ents: &[&acadrust::EntityType], states: &HashMap<String, crate::LayerState>) -> bool {
    ents.iter()
        .all(|e| matches!(e, acadrust::EntityType::Viewport(_)) || !entity_can_show(e, states))
}

fn hide_unplottable(states: &mut HashMap<String, crate::LayerState>) {
    for state in states.values_mut() {
        state.visible &= state.plottable;
    }
}

pub(crate) fn origin_options(prepared: &PreparedLayout<'_>) -> Result<RichBuildOptions, crate::CadError> {
    let bbox = prepared.smart_bbox
        .ok_or_else(|| crate::CadError::empty_drawing("no drawable bounding box"))?;
    Ok(page_options(PdfViewport::from_bbox(bbox, prepared.ucs_deg), bbox, true, None, None))
}

fn page_options(
    vp: PdfViewport,
    target_bbox: (f64, f64, f64, f64),
    allow_subpixel_cull: bool,
    shx_dir: Option<&str>,
    layer_filter: Option<&std::collections::HashSet<String>>,
) -> RichBuildOptions {
    let margin = 8.0 / vp.scale.max(1e-9);
    RichBuildOptions {
        px_per_unit: vp.scale,
        cull_bbox: Some([
            target_bbox.0 - margin,
            target_bbox.1 - margin,
            target_bbox.2 + margin,
            target_bbox.3 + margin,
        ]),
        view_span_world: ((vp.width_pt.max(vp.height_pt) as f64) / vp.scale.max(1e-9)) * 2.0,
        allow_subpixel_cull,
        allow_mega_guard: true,
        text_only: false,
        expand_complex_linetypes: true,
        generate_hatch_patterns: true,
        decode_rasters: true,
        shx_dir: shx_dir.map(String::from),
        layer_filter: layer_filter.cloned(),
        include_nonplot: false,
        skip_acis_wireframe: false,
        shaded_3d_handles: None,
        allow_raster_lod: false,
    }
}

/// The page's target bbox and viewport, and whether a --plot page shows the layout's whole
/// sheet (always false without --plot).
fn resolve_pdf_page_target(
    ctx: &PdfPageRenderCtx<'_, '_>,
) -> Result<((f64, f64, f64, f64), PdfViewport, bool), crate::CadError> {
    let target_bbox = if let Some((x0, y0, x1, y1)) = ctx.bbox_opt {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err(crate::CadError::InvalidBBox(
                "InvalidBBox: bbox coordinates must be finite numbers".to_string(),
            ));
        }
        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    } else if let Some(sb) = ctx.prepared.smart_bbox {
        sb
    } else {
        return Err(crate::CadError::EmptyDrawing(
            "Empty drawing: no drawable bounding box".to_string(),
        ));
    };
    let (vp, plot_whole_sheet) = if let Some(p) = ctx.plot {
        let page = p
            .viewport(ctx.doc, ctx.prepared)
            .map_err(|e| crate::CadError::from_message(&e))?;
        (page.vp, page.whole_sheet)
    } else {
        (PdfViewport::from_bbox(target_bbox, ctx.prepared.ucs_deg), false)
    };
    Ok((target_bbox, vp, plot_whole_sheet))
}

fn draw_pdf_revcloud_boxes(
    emitter: &mut PdfEmitter<'_, '_>,
    revcloud_boxes: &[(f64, f64, f64, f64, [u8; 3])],
) {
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
}

fn render_prepared_into_pdf_doc(
    pdf_doc: &mut Document,
    ctx: PdfPageRenderCtx<'_, '_>,
    layers: &mut Layers,
) -> Result<PdfPageInfo, String> {
    let (target_bbox, vp, plot_whole_sheet) =
        resolve_pdf_page_target(&ctx).map_err(|e| e.message().to_string())?;
    let PdfPageRenderCtx {
        doc,
        parent_path,
        prepared,
        label,
        theme,
        ctb,
        font,
        font_scan,
        fallback_fonts,
        coord_grid,
        revcloud_boxes,
        layer_filter,
        plot,
        shx_dir,
        lines_merge,
        sheet_targets,
        current_page_idx,
        scale_bbox_opt,
        model_units,
        ..
    } = ctx;
    let opts = page_options(vp, target_bbox, plot.is_none(), shx_dir, layer_filter);
    let (ir, mut pdf_primitives) = build_for_pdf(
        doc, parent_path, prepared, &opts, font_scan.map(|(f, _)| f),
    );
    ir.check_publish_limits()?;
    let shx_reg = crate::render::shx_registry_for_render(shx_dir, parent_path, doc);
    let missing_glyphs = scan_ir_missing_glyphs(
        &ir,
        font_scan.map(|(f, _)| f),
        font_scan.map(|(_, s)| s),
        Some(shx_reg.as_ref()),
        None,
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
    crate::cache_version::check_cancelled()?;
    layers.begin_page(std::mem::take(&mut pdf_primitives.placements));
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
    // ISO 128-20 default pen: 0.25 mm = 0.70 pt (0.18 mm = 0.50 pt for very dense >60k sheets).
    let base_lw = if prepared.visible_entities > 60_000 {
        0.50
    } else {
        0.70
    };

    let (drawn, text_drawn, lossy_closed_shapes, fill_fallbacks, pending_links) = {
        let mut emitter = PdfEmitter::new(
            PdfEmitterInit {
                ir: &ir,
                lut: &lut,
                vp,
                font,
                font_metrics: font_scan.map(|(f, _)| f),
                fallback_fonts,
                shx_reg: Some(shx_reg.as_ref()),
                sheet_targets,
                current_page_idx,
                base_lw,
            },
            &mut surface,
            layers,
            plot,
        );
        let use_darken = lines_merge && theme != ThemeMode::Dark;
        if use_darken {
            emitter.surface.push_blend_mode(krilla::blend::BlendMode::Darken);
        }
        emitter.emit_all(&pdf_primitives);
        if use_darken {
            emitter.surface.pop();
        }

        draw_pdf_revcloud_boxes(&mut emitter, revcloud_boxes);

        if coord_grid {
            emitter.draw_coord_grid(target_bbox, 4);
        }

        (emitter.drawn, emitter.text_drawn, emitter.lossy_closed_shapes, emitter.fill_fallbacks, emitter.pending_links)
    };

    surface.finish();
    geo_links::attach_page_links(&mut page, pending_links);
    page.finish();
    // A sheet page, fitted (a --bbox crop, the whole layout, each page of --layout all) or a
    // --plot, is calibrated by its viewports or marked uncalibrated (#1308). A printed 1:N does
    // not survive either: a fit rescales the sheet, and a plot applies the layout's own plot
    // scale (a half-size 1:2) and may show several view scales or no title text at all (#1719).
    // `vp.scale` already carries that plot scale, so both share one invariant. Model pages carry
    // no viewports (`PreparedLayout::ps_viewports` is paper-only), so they keep their own scale.
    let frame_scale = if prepared.ps_viewports.is_empty() {
        frame_scale::FrameScale::NoViewport
    } else {
        let region = if plot.is_some() {
            // The plotted paper is what the page shows, so it bounds the views (a plot is never
            // --bbox cropped: `validate_pdf_export_mem_opts` rejects the pair). It is the sheet
            // frame only for a layout plot; a window, limits or extents plot is a region of the
            // sheet and passes `None`, like a crop, so it cannot pick a sheet-bound scale.
            debug_assert!(ctx.bbox_opt.is_none(), "--plot cannot be combined with --bbox");
            let paper = frame_scale::page_paper_bounds(vp);
            frame_scale::FrameRegion { bounds: paper, sheet_frame: plot_whole_sheet.then_some(paper) }
        } else {
            frame_scale::FrameRegion {
                bounds: scale_bbox_opt.unwrap_or(target_bbox).into(),
                sheet_frame: scale_bbox_opt.or_else(|| ctx.bbox_opt.is_none().then_some(target_bbox)).map(Into::into),
            }
        };
        frame_scale::resolve(doc, model_units, prepared, vp, region, &ir)
    };
    let (vp_mm_per_pt, model_mm_per_paper_mm) =
        page_measure(&frame_scale, model_units, &prepared.raw_layout, vp);
    let geo_measure = geo_links::compute_page_geo_measure(doc, Some(parent_path), &prepared.raw_layout, &vp);

    Ok(PdfPageInfo {
        model_offset: (!vp.do_rot).then(|| [vp.pad / vp.scale - vp.xmin, vp.pad / vp.scale - vp.ymin]),
        physical_plot: plot.is_some(),
        layout: prepared.decoded_layout.clone(),
        label: label.to_string(),
        width_pt: vp.width_pt,
        height_pt: vp.height_pt,
        model_mm_per_paper_mm,
        wide_dash_fallbacks: ir.wide_dash_fallbacks,
        ambiguous_frame_scale: matches!(frame_scale, frame_scale::FrameScale::Ambiguous | frame_scale::FrameScale::Mixed(_)),
        detail_measures: match frame_scale {
            frame_scale::FrameScale::Mixed(views) => views,
            _ => Vec::new(),
        },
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
        block_skips: ir.block_skips(),
        linetype_rep_limits: ir.linetype_rep_limits,
        hatch_limits: ir.hatch_limits,
        vp_mm_per_pt,
        invalid_lineage: ir.unsupported_kinds.contains(&"INVALID_ENTITY_LINEAGE"),
        lossy_closed_shapes,
        fill_fallbacks,
        geo_measure,
    })
}

fn push_page_geometry_reasons(pages: &[PdfPageInfo], reasons: &mut Vec<String>) {
    let mut limits = crate::rich_ir::HatchLimits::default();
    for page in pages {
        limits.include(&page.hatch_limits);
    }
    limits.append_reason(reasons);
    crate::rich_ir::report_fill_fallbacks(pages.iter().map(|p| p.fill_fallbacks).sum(), reasons);
    // Closed shapes whose area even exact points in a frame of their own could not keep (#894).
    let lossy: usize = pages.iter().map(|p| p.lossy_closed_shapes).sum();
    if lossy > 0 {
        reasons.push(format!("pdf_closed_shape_area_lossy({lossy})"));
    }
}

fn push_linetype_limits(pages: &[PdfPageInfo], reasons: &mut Vec<String>) {
    if let [page] = pages {
        return page.linetype_rep_limits.append_reason(reasons);
    }
    let mut linetypes = crate::rich_ir::linetype::RepLimitHits::default();
    for page in pages {
        linetypes.merge(&page.linetype_rep_limits);
    }
    linetypes.append_reason(reasons);
}

/// Millimetres per point and Model mm per paper mm: a calibrated sheet viewport's,
/// else the Model unit measure resolves (#1358).
fn page_measure(
    frame_scale: &frame_scale::FrameScale,
    model_units: &ModelUnits<'_>,
    raw_layout: &str,
    vp: PdfViewport,
) -> (Option<f64>, Option<f64>) {
    if let frame_scale::FrameScale::Calibrated(mm) = *frame_scale {
        return (Some(mm), Some(mm / crate::pdf_ingest::PT_TO_MM));
    }
    // A sheet without a calibrated viewport has no Model unit to resolve.
    let model_mm = if raw_layout.eq_ignore_ascii_case("Model") { model_units.mm() } else { None };
    (
        compute_page_vp_mm_per_pt(model_mm, raw_layout, vp.scale),
        vp.model_mm_per_paper_mm(raw_layout, model_mm),
    )
}

fn compute_page_vp_mm_per_pt(mm_per_unit: Option<f64>, raw_layout: &str, pt_per_unit: f64) -> Option<f64> {
    if !raw_layout.eq_ignore_ascii_case("Model") || !pt_per_unit.is_finite() || pt_per_unit <= 1e-12 {
        return None;
    }
    let mm_per_unit = mm_per_unit?;
    let mm_per_pt = mm_per_unit / pt_per_unit;
    (mm_per_pt.is_finite() && mm_per_pt > 0.0).then_some(mm_per_pt)
}

fn append_wide_dash_fallbacks(pages: &[PdfPageInfo], reasons: &mut Vec<String>) {
    let mut flags = crate::rich_ir::normalize::WideDashFallbacks::default();
    for page in pages {
        flags.merge(page.wide_dash_fallbacks);
    }
    flags.append_reasons(reasons);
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

fn new_pdf_document(path: &Path) -> Document {
    let mut pdf_doc = Document::new_with(krilla::SerializeSettings {
        enable_tagging: true,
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
    pdf_doc
}

fn sum_block_skips(pages: &[PdfPageInfo]) -> crate::rich_ir::BlockSkips {
    let mut total = crate::rich_ir::BlockSkips::default();
    for p in pages {
        total.cycles += p.block_skips.cycles;
        total.depth += p.block_skips.depth;
        total.unresolved += p.block_skips.unresolved;
    }
    total
}

fn load_pdf_ctb(ctb_path: Option<&str>, degraded_reasons: &mut Vec<String>) -> Option<CtbMap> {
    match ctb_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => match crate::ctb::parse_ctb_file_checked(Path::new(p)) {
            Ok(m) => Some(m),
            Err(err) => {
                degraded_reasons.push(format!("ctb_unreadable({p}: {err})"));
                None
            }
        },
        None => None,
    }
}

struct PdfSource<'a> {
    path_str: &'a str,
    out_path_str: &'a str,
    shx_dir: Option<&'a str>,
    doc: &'a CadDocument,
    probe: &'a crate::ProbeInfo,
    xref_status: &'a [crate::fidelity_ext::XrefStatusItem],
    doc_hit: bool,
    font_source: Option<String>,
    degraded_reasons: Vec<String>,
}

fn finish_pdf(
    source: PdfSource<'_>,
    mut pdf_doc: Document,
    pages: Vec<PdfPageInfo>,
    pdf_layers: &Layers,
) -> Result<PdfExportOutcome, String> {
    let PdfSource {
        path_str, out_path_str, shx_dir, doc, probe, xref_status, doc_hit, font_source, mut degraded_reasons,
    } = source;
    let path = Path::new(path_str);
    append_wide_dash_fallbacks(&pages, &mut degraded_reasons);
    attach_page_outlines(&mut pdf_doc, &pages);
    push_linetype_limits(&pages, &mut degraded_reasons);
    if pages.iter().any(|p| p.invalid_lineage) {
        degraded_reasons.push("invalid_entity_lineage".into());
    }
    push_page_geometry_reasons(&pages, &mut degraded_reasons);
    crate::append_render_doc_degraded_reasons(
        &mut degraded_reasons,
        doc,
        probe,
        xref_status,
        shx_dir,
        Some(path),
        sum_block_skips(&pages),
    );
    let size_kb = publication::finish(pdf_doc, path, Path::new(out_path_str), &pages, pdf_layers, doc, &mut degraded_reasons)?;
    let total_pages = pages.len();
    let missing_glyphs = merge_missing_glyphs(
        pages.iter().filter_map(|p| p.missing_glyphs.clone()),
    );
    if let Some(mg) = &missing_glyphs {
        degraded_reasons.push(crate::render::missing_glyphs_degraded_reason(mg));
    }
    let bbox = summary_pdf_bbox(&pages);
    let degraded = !degraded_reasons.is_empty();
    crate::cad_flow_step!(
        "render.out",
        format!(
            "{}->{},pdf",
            crate::cad_trace::compact_path(path_str),
            crate::cad_trace::compact_path(out_path_str)
        ),
        format!("pages={total_pages},kb={size_kb}")
    );
    Ok(PdfExportOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        bbox,
        pages,
        total_pages,
        skipped_layouts: Vec::new(),
        size_kb,
        doc_cache_hit: doc_hit,
        missing_glyphs,
        font_source,
        degraded,
        degraded_reasons,
    })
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
    export_pdf(&PdfExportOpts {
        path: path_str,
        out_path: out_path_str,
        layout: layout_arg,
        auto_rotate,
        theme: theme_str,
        bbox_opt,
        font_path,
        ctb_path,
        coord_grid,
        layers: None,
        physical: false,
        stb_layers: None,
        shx_dir: None,
        lines_merge: false,
    })
}

struct BuiltPdfDocument {
    doc: Arc<CadDocument>,
    probe: crate::ProbeInfo,
    xref_status: Vec<crate::fidelity_ext::XrefStatusItem>,
    doc_hit: bool,
    font_source: Option<String>,
    degraded_reasons: Vec<String>,
    pdf_doc: Document,
    pages: Vec<PdfPageInfo>,
    skipped_layouts: Vec<String>,
    pdf_layers: Layers,
    _pdf_budget: crate::memory_budget::Reservation<'static>,
}

struct AllLayoutsRenderCtx<'a> {
    doc: &'a CadDocument,
    path: &'a Path,
    auto_rotate: bool,
    physical: bool,
    theme: ThemeMode,
    ctb: Option<&'a CtbMap>,
    font: Option<KrillaFont>,
    font_scan: Option<(&'a LazyFont, &'a str)>,
    fallback_fonts: &'a [(Arc<LazyFont>, KrillaFont)],
    coord_grid: bool,
    layer_filter: Option<&'a std::collections::HashSet<String>>,
    plot: Option<&'a Plot>,
    shx_dir: Option<&'a str>,
    lines_merge: bool,
}

fn parse_layer_filter(layers: Option<&[String]>) -> Option<std::collections::HashSet<String>> {
    layers.and_then(|ls| {
        let s: std::collections::HashSet<String> = ls
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        if s.is_empty() { None } else { Some(s) }
    })
}

fn render_all_layouts_into_pdf(
    pdf_doc: &mut Document,
    pdf_layers: &mut Layers,
    ctx: &AllLayoutsRenderCtx<'_>,
) -> Result<(Vec<PdfPageInfo>, Vec<String>), crate::CadError> {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(ctx.doc, Some(ctx.path));
    let mut layer_states = build_layer_states(ctx.doc);
    if ctx.physical {
        hide_unplottable(&mut layer_states);
    }
    let all_layouts = collect_layouts(ctx.doc);
    let mut candidates: Vec<(String, PreparedLayout<'_>)> = Vec::new();
    let mut skipped_layouts = Vec::new();
    for (raw_name, br_h) in all_layouts {
        if ctx.physical && raw_name.eq_ignore_ascii_case("model") {
            continue;
        }
        let decoded = decode_ctx.decode_text(&raw_name, "");
        let ents = layout_entities(ctx.doc, br_h);
        if ctx.physical
            && !ents
                .iter()
                .any(|e| !matches!(e, acadrust::EntityType::Viewport(v) if v.id == 1))
        {
            skipped_layouts.push(decoded);
            continue;
        }
        if !ents.iter().any(|e| entity_can_show(e, &layer_states)) {
            skipped_layouts.push(decoded);
            continue;
        }
        let unused = shows_only_viewports(&ents, &layer_states);
        let block = crate::rich_ir::normalize::LayoutBlock {
            raw_layout: raw_name, block_record_handle: br_h, ents,
        };
        let prepared = PreparedLayout::prepare_render_block(
            ctx.doc, ctx.path, block, layer_states.clone(),
            crate::rich_ir::normalize::RenderFrame {
                auto_rotate: ctx.auto_rotate, need_bbox: true, shx_dir: ctx.shx_dir,
            },
        )?;
        // Other objects without bounds, such as an XLINE, stay an error: they would be lost.
        // An OFF INSERT whose members all inherit OFF shows nothing either.
        if (unused || prepared.visible_entities == 0) && prepared.smart_bbox.is_none() {
            skipped_layouts.push(decoded);
            continue;
        }
        candidates.push((decoded, prepared));
    }
    let labels: Vec<String> = candidates.iter().map(|(l, _)| l.clone()).collect();
    let sheet_targets = geo_links::build_sheet_targets(&labels);
    let model_units = ModelUnits::new(ctx.doc);
    let mut pages = Vec::with_capacity(candidates.len());
    for (page_idx, (decoded, prepared)) in candidates.iter().enumerate() {
        let info = render_prepared_into_pdf_doc(
            pdf_doc,
            PdfPageRenderCtx {
                doc: ctx.doc,
                parent_path: ctx.path,
                prepared,
                label: decoded,
                theme: ctx.theme,
                ctb: ctx.ctb,
                bbox_opt: None,
                font: ctx.font.clone(),
                font_scan: ctx.font_scan,
                fallback_fonts: ctx.fallback_fonts,
                coord_grid: ctx.coord_grid,
                revcloud_boxes: &[],
                layer_filter: ctx.layer_filter,
                plot: ctx.plot,
                shx_dir: ctx.shx_dir,
                lines_merge: ctx.lines_merge,
                sheet_targets: &sheet_targets,
                current_page_idx: page_idx,
                scale_bbox_opt: None,
                model_units: &model_units,
            },
            pdf_layers,
        )
        .map_err(|e| crate::CadError::from_message(&format!("PDF layout {decoded:?}: {e}")))?;
        pages.push(info);
    }
    if pages.is_empty() {
        return Err(crate::CadError::empty_drawing(
            "No non-empty layouts found for --layout all",
        ));
    }
    Ok((pages, skipped_layouts))
}

fn validate_pdf_export_mem_opts(opts: &PdfExportMemOpts<'_>) -> Result<(), crate::CadError> {
    crate::error_classify::validate_theme_typed(opts.theme)?;
    if opts.physical
        && (opts.bbox_opt.is_some()
            || opts.coord_grid
            || opts.layout.eq_ignore_ascii_case("auto")
            || opts.layout.eq_ignore_ascii_case("model")
            || opts.theme.eq_ignore_ascii_case("dark"))
    {
        return Err(crate::CadError::invalid_args(
            "InvalidArgs: plot requires a named paper layout or all, without cropping, grid or dark theme",
        ));
    }
    if !opts.physical && opts.stb_layers.is_some() {
        return Err(crate::CadError::invalid_args(
            "InvalidArgs: stb_layers requires plot",
        ));
    }
    if opts.layout.eq_ignore_ascii_case("all") && opts.bbox_opt.is_some() {
        return Err(crate::CadError::invalid_args(
            "InvalidArgs: --bbox cannot be combined with --layout all (each layout has distinct coordinate extents)",
        ));
    }
    Ok(())
}

fn build_pdf_document(
    opts: &PdfExportMemOpts<'_>,
    lines_merge: bool,
) -> Result<BuiltPdfDocument, crate::CadError> {
    build_pdf_document_with_scale(opts, lines_merge, None)
}

fn build_pdf_document_with_scale(
    opts: &PdfExportMemOpts<'_>,
    lines_merge: bool,
    scale_bbox_opt: Option<(f64, f64, f64, f64)>,
) -> Result<BuiltPdfDocument, crate::CadError> {
    validate_pdf_export_mem_opts(opts)?;
    let auto_rotate = opts.auto_rotate && !opts.physical;
    let layer_filter = parse_layer_filter(opts.layers);
    let path = Path::new(opts.path);
    let (doc, mut probe, doc_hit) = load_cached_doc(path)?;
    let plot = opts
        .physical
        .then(|| Plot::new(&doc, opts.ctb_path, opts.stb_layers))
        .transpose()?;
    let ctb_path = opts.ctb_path.filter(|_| !opts.physical);
    let pdf_budget = crate::memory_budget::reserve_typed(
        "PDF scene & stream",
        doc.entities().count().saturating_mul(768).max(4 << 20),
    )?;
    let mut degraded_reasons: Vec<String> = Vec::new();
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    let theme = parse_theme(opts.theme);
    let ctb = load_pdf_ctb(ctb_path, &mut degraded_reasons);
    let (font_scan_pair, font_warn) = crate::render::load_font_with_source_checked(opts.font_path);
    if let Some(w) = font_warn {
        degraded_reasons.push(w);
    }
    let font_source = font_scan_pair.as_ref().map(|(_, s)| s.clone());
    let font = font_scan_pair.as_ref().and_then(|(f, _)| f.pdf_font());
    let font_scan = font_scan_pair
        .as_ref()
        .map(|(f, s)| (f.as_ref(), s.as_str()));
    let fallback_fonts: Vec<(Arc<LazyFont>, KrillaFont)> =
        crate::render::load_fallback_fonts(font_source.as_deref())
            .into_iter()
            .filter_map(|lf| lf.pdf_font().map(|kf| (lf, kf)))
            .collect();
    let mut pdf_doc = new_pdf_document(path);
    let mut pdf_layers = Layers::new(layer_filter.is_some());

    let (pages, skipped_layouts) = if opts.layout.eq_ignore_ascii_case("all") {
        render_all_layouts_into_pdf(
            &mut pdf_doc,
            &mut pdf_layers,
            &AllLayoutsRenderCtx {
                doc: &doc,
                path,
                auto_rotate,
                physical: opts.physical,
                theme,
                ctb: ctb.as_ref(),
                font,
                font_scan,
                fallback_fonts: &fallback_fonts,
                coord_grid: opts.coord_grid,
                layer_filter: layer_filter.as_ref(),
                plot: plot.as_ref(),
                shx_dir: opts.shx_dir,
                lines_merge,
            },
        )?
    } else {
        let mut prepared = PreparedLayout::prepare_render(&doc, path, opts.layout, crate::rich_ir::normalize::RenderFrame {
            auto_rotate, need_bbox: opts.bbox_opt.is_none(), shx_dir: opts.shx_dir,
        })?;
        // One sheet: report its own scale even when an all-pages cache entry served it.
        // `all` keeps the book-level probe, which `for_layout("all")` leaves untouched too.
        probe.project_layout(&prepared.raw_layout);
        if opts.physical {
            hide_unplottable(&mut prepared.layer_states);
        }
        let label = prepared.decoded_layout.clone();
        let empty_targets = HashMap::new();
        let model_units = ModelUnits::new(&doc);
        let info = render_prepared_into_pdf_doc(
            &mut pdf_doc,
            PdfPageRenderCtx {
                doc: &doc,
                parent_path: path,
                prepared: &prepared,
                label: &label,
                theme,
                ctb: ctb.as_ref(),
                bbox_opt: opts.bbox_opt,
                font,
                font_scan,
                fallback_fonts: &fallback_fonts,
                coord_grid: opts.coord_grid,
                revcloud_boxes: &[],
                layer_filter: layer_filter.as_ref(),
                plot: plot.as_ref(),
                shx_dir: opts.shx_dir,
                lines_merge,
                sheet_targets: &empty_targets,
                current_page_idx: 0,
                scale_bbox_opt,
                model_units: &model_units,
            },
            &mut pdf_layers,
        )?;
        (vec![info], Vec::new())
    };

    Ok(BuiltPdfDocument {
        doc,
        probe,
        xref_status,
        doc_hit,
        font_source,
        degraded_reasons,
        pdf_doc,
        pages,
        skipped_layouts,
        pdf_layers,
        _pdf_budget: pdf_budget,
    })
}

fn finalize_pdf_outcome(
    built: BuiltPdfDocument,
    opts: &PdfExportMemOpts<'_>,
    out_path_opt: Option<&str>,
) -> Result<(PdfExportOutcome, Option<Vec<u8>>), crate::CadError> {
    let BuiltPdfDocument {
        doc,
        probe,
        xref_status,
        doc_hit,
        font_source,
        mut degraded_reasons,
        mut pdf_doc,
        pages,
        skipped_layouts,
        pdf_layers,
        _pdf_budget,
    } = built;
    let path_str = opts.path;
    let path = Path::new(path_str);
    append_wide_dash_fallbacks(&pages, &mut degraded_reasons);
    attach_page_outlines(&mut pdf_doc, &pages);
    push_linetype_limits(&pages, &mut degraded_reasons);
    if pages.iter().any(|p| p.invalid_lineage) {
        degraded_reasons.push("invalid_entity_lineage".into());
    }
    push_page_geometry_reasons(&pages, &mut degraded_reasons);
    crate::append_render_doc_degraded_reasons(
        &mut degraded_reasons,
        &doc,
        &probe,
        &xref_status,
        opts.shx_dir,
        Some(path),
        sum_block_skips(&pages),
    );
    let (size_kb, bytes_opt) = match out_path_opt {
        Some(out_path_str) => {
            let kb = publication::finish(
                pdf_doc,
                path,
                Path::new(out_path_str),
                &pages,
                &pdf_layers,
                &doc,
                &mut degraded_reasons,
            )?;
            (kb, None)
        }
        None => {
            let bytes = publication::finalize_bytes(
                pdf_doc,
                &pages,
                &pdf_layers,
                &doc,
                &mut degraded_reasons,
            )?;
            let kb = (bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
            (kb, Some(bytes))
        }
    };
    let total_pages = pages.len();
    let missing_glyphs = merge_missing_glyphs(
        pages.iter().filter_map(|p| p.missing_glyphs.clone()),
    );
    if let Some(mg) = &missing_glyphs {
        degraded_reasons.push(crate::render::missing_glyphs_degraded_reason(mg));
    }
    let bbox = summary_pdf_bbox(&pages);
    let degraded = !degraded_reasons.is_empty();
    if let Some(out_path_str) = out_path_opt {
        crate::cad_flow_step!(
            "render.out",
            format!(
                "{}->{},pdf",
                crate::cad_trace::compact_path(path_str),
                crate::cad_trace::compact_path(out_path_str)
            ),
            format!("pages={total_pages},kb={size_kb}")
        );
    }
    Ok((
        PdfExportOutcome {
            ok: true,
            out_path: out_path_opt.unwrap_or("").to_string(),
            bbox,
            pages,
            total_pages,
            skipped_layouts,
            size_kb,
            doc_cache_hit: doc_hit,
            missing_glyphs,
            font_source,
            degraded,
            degraded_reasons,
        },
        bytes_opt,
    ))
}

/// Pure-memory vector PDF exporter backed by [`PdfExportMemOpts`].
pub fn export_pdf_to_vec(
    opts: &PdfExportMemOpts<'_>,
) -> Result<(PdfExportOutcome, Vec<u8>), crate::CadError> {
    let built = build_pdf_document(opts, false)?;
    let (outcome, bytes) = finalize_pdf_outcome(built, opts, None)?;
    let bytes = bytes.ok_or_else(|| crate::CadError::runtime("PDF bytes missing"))?;
    Ok((outcome, bytes))
}

/// Unified vector PDF exporter backed by [`PdfExportOpts`].
pub fn export_pdf(pdf_opts: &PdfExportOpts<'_>) -> Result<PdfExportOutcome, String> {
    export_pdf_with_scale_bbox(pdf_opts, None).map_err(String::from)
}

pub(crate) fn export_pdf_with_scale_bbox(
    pdf_opts: &PdfExportOpts<'_>,
    scale_bbox_opt: Option<(f64, f64, f64, f64)>,
) -> Result<PdfExportOutcome, crate::CadError> {
    let mem_opts = PdfExportMemOpts::from(pdf_opts);
    let built = build_pdf_document_with_scale(&mem_opts, pdf_opts.lines_merge, scale_bbox_opt)?;
    let (outcome, _) = finalize_pdf_outcome(built, &mem_opts, Some(pdf_opts.out_path))?;
    Ok(outcome)
}

/// Split-frame PDFs use the bounds of each detected sheet, not a single crop.
pub fn validate_split_frame_pdf_crop(has_crop: bool) -> Result<(), String> {
    if has_crop {
        return Err("InvalidArgs: split-frame PDF export does not support bbox or norm; omit the crop or export one cropped PDF".into());
    }
    Ok(())
}

pub(crate) struct PdfFrameCrop {
    pub label: String,
    pub crop_bbox: (f64, f64, f64, f64),
    pub scale_bbox: Option<(f64, f64, f64, f64)>,
}

pub(crate) struct PdfFrameCropsOpts<'a> {
    pub path_str: &'a str,
    pub out_path_str: &'a str,
    pub layout_arg: &'a str,
    pub auto_rotate: bool,
    pub theme_str: &'a str,
    pub frames: &'a [PdfFrameCrop],
    pub font_path: Option<&'a str>,
    pub ctb_path: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
    /// Draw the world-coordinate ruler grid on every page, like the single-frame PDF route does
    /// for `--grid`; combined frame PDFs used to hard-code it off and drop the flag (#1341).
    pub coord_grid: bool,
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
    let crops: Vec<PdfFrameCrop> = frames
        .iter()
        .map(|(label, crop_bbox)| PdfFrameCrop {
            label: label.clone(),
            crop_bbox: *crop_bbox,
            scale_bbox: None,
        })
        .collect();
    export_pdf_frame_crops(&PdfFrameCropsOpts {
        path_str,
        out_path_str,
        layout_arg,
        auto_rotate,
        theme_str,
        frames: &crops,
        font_path,
        ctb_path,
        shx_dir: None,
        coord_grid: false,
    })
    .map_err(String::from)
}

/// Export multiple frame crops while calibrating PaperSpace viewports against each unpadded frame.
pub(crate) fn export_pdf_frame_crops(
    opts: &PdfFrameCropsOpts<'_>,
) -> Result<PdfExportOutcome, crate::CadError> {
    let path = Path::new(opts.path_str);
    let (doc, mut probe, doc_hit) = load_cached_doc(path)?;
    let _pdf_frames_budget = crate::memory_budget::reserve_typed(
        "PDF frames stream",
        doc.entities()
            .count()
            .saturating_mul(768)
            .saturating_add(opts.frames.len().saturating_mul(2 << 20))
            .max(4 << 20),
    )?;
    let mut degraded_reasons: Vec<String> = Vec::new();
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    let layer_states = build_layer_states(&doc);
    let (raw_layout, block_record_handle, ents, _summaries) =
        resolve_active_layout(&doc, opts.layout_arg, &layer_states)?;
    let block = crate::rich_ir::normalize::LayoutBlock { raw_layout, block_record_handle, ents };
    let prepared = PreparedLayout::prepare_render_block(
        &doc, path, block, layer_states,
        crate::rich_ir::normalize::RenderFrame {
            auto_rotate: opts.auto_rotate, need_bbox: false, shx_dir: opts.shx_dir,
        },
    )?;
    probe.project_layout(&prepared.raw_layout);
    let theme = parse_theme(opts.theme_str);
    let ctb = load_pdf_ctb(opts.ctb_path, &mut degraded_reasons);
    let (font_scan_pair, font_warn) = crate::render::load_font_with_source_checked(opts.font_path);
    if let Some(w) = font_warn {
        degraded_reasons.push(w);
    }
    let font_source = font_scan_pair.as_ref().map(|(_, s)| s.clone());
    let font = font_scan_pair.as_ref().and_then(|(f, _)| f.pdf_font());
    let font_scan = font_scan_pair
        .as_ref()
        .map(|(f, s)| (f.as_ref(), s.as_str()));
    let mut pdf_doc = new_pdf_document(path);
    let mut pages = Vec::with_capacity(opts.frames.len());
    let mut pdf_layers = Layers::new(false);
    let fallback_fonts: Vec<(Arc<LazyFont>, KrillaFont)> =
        crate::render::load_fallback_fonts(font_source.as_deref())
            .into_iter()
            .filter_map(|lf| lf.pdf_font().map(|kf| (lf, kf)))
            .collect();
    let frame_labels: Vec<String> = opts.frames.iter().map(|c| c.label.clone()).collect();
    let sheet_targets = geo_links::build_sheet_targets(&frame_labels);
    let model_units = ModelUnits::new(&doc);

    for (page_idx, crop) in opts.frames.iter().enumerate() {
        let info = render_prepared_into_pdf_doc(
            &mut pdf_doc,
            PdfPageRenderCtx {
                doc: &doc,
                parent_path: path,
                prepared: &prepared,
                label: &crop.label,
                theme,
                ctb: ctb.as_ref(),
                bbox_opt: Some(crop.crop_bbox),
                font: font.clone(),
                font_scan,
                fallback_fonts: &fallback_fonts,
                coord_grid: opts.coord_grid,
                revcloud_boxes: &[],
                layer_filter: None,
                plot: None,
                shx_dir: opts.shx_dir,
                lines_merge: false,
                sheet_targets: &sheet_targets,
                current_page_idx: page_idx,
                scale_bbox_opt: crop.scale_bbox,
                model_units: &model_units,
            },
            &mut pdf_layers,
        )?;
        pages.push(info);
    }

    finish_pdf(PdfSource {
        path_str: opts.path_str, out_path_str: opts.out_path_str, doc: &doc, probe: &probe,
        shx_dir: opts.shx_dir, xref_status: &xref_status, doc_hit, font_source, degraded_reasons,
    }, pdf_doc, pages, &pdf_layers)
    .map_err(|e| crate::CadError::from_message(&e))
}

struct BuiltDiffRedlinePdf {
    doc: Arc<CadDocument>,
    probe: crate::ProbeInfo,
    xref_status: Vec<crate::fidelity_ext::XrefStatusItem>,
    doc_hit: bool,
    font_source: Option<String>,
    degraded_reasons: Vec<String>,
    pdf_doc: Document,
    info: PdfPageInfo,
    pdf_layers: Layers,
}

fn build_diff_redline_pdf(
    opts: &RedlinePdfMemOpts<'_>,
) -> Result<BuiltDiffRedlinePdf, crate::CadError> {
    let path = Path::new(opts.path_b);
    let (doc, mut probe, doc_hit) = load_cached_doc(path)?;
    let mut degraded_reasons: Vec<String> = Vec::new();
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    let prepared = PreparedLayout::prepare(&doc, path, opts.layout, opts.auto_rotate, true)?;
    probe.project_layout(&prepared.raw_layout);
    let theme = parse_theme(opts.theme);
    let (font_scan_pair, font_warn) = crate::render::load_font_with_source_checked(opts.font_path);
    if let Some(w) = font_warn {
        degraded_reasons.push(w);
    }
    let font_source = font_scan_pair.as_ref().map(|(_, s)| s.clone());
    let font = font_scan_pair.as_ref().and_then(|(f, _)| f.pdf_font());
    let font_scan = font_scan_pair
        .as_ref()
        .map(|(f, s)| (f.as_ref(), s.as_str()));
    let mut pdf_doc = new_pdf_document(path);
    let mut pdf_layers = Layers::new(false);
    let fallback_fonts: Vec<(Arc<LazyFont>, KrillaFont)> =
        crate::render::load_fallback_fonts(font_source.as_deref())
            .into_iter()
            .filter_map(|lf| lf.pdf_font().map(|kf| (lf, kf)))
            .collect();
    let empty_targets = HashMap::new();
    let model_units = ModelUnits::new(&doc);
    let info = render_prepared_into_pdf_doc(
        &mut pdf_doc,
        PdfPageRenderCtx {
            doc: &doc,
            parent_path: path,
            prepared: &prepared,
            label: "DIFF_REDLINE",
            theme,
            ctb: None,
            bbox_opt: None,
            font,
            font_scan,
            fallback_fonts: &fallback_fonts,
            coord_grid: false,
            revcloud_boxes: opts.revcloud_boxes,
            layer_filter: None,
            plot: None,
            shx_dir: None,
            lines_merge: false,
            sheet_targets: &empty_targets,
            current_page_idx: 0,
            scale_bbox_opt: None,
            model_units: &model_units,
        },
        &mut pdf_layers,
    )?;
    Ok(BuiltDiffRedlinePdf {
        doc,
        probe,
        xref_status,
        doc_hit,
        font_source,
        degraded_reasons,
        pdf_doc,
        info,
        pdf_layers,
    })
}

fn finalize_diff_redline_pdf(
    built: BuiltDiffRedlinePdf,
    path: &Path,
    out_path_opt: Option<&str>,
) -> Result<(PdfExportOutcome, Option<Vec<u8>>), crate::CadError> {
    let BuiltDiffRedlinePdf {
        doc,
        probe,
        xref_status,
        doc_hit,
        font_source,
        mut degraded_reasons,
        pdf_doc,
        info,
        pdf_layers,
    } = built;
    info.wide_dash_fallbacks.append_reasons(&mut degraded_reasons);
    crate::append_render_doc_degraded_reasons(
        &mut degraded_reasons,
        &doc,
        &probe,
        &xref_status,
        None,
        Some(path),
        info.block_skips,
    );
    info.linetype_rep_limits.append_reason(&mut degraded_reasons);
    if info.invalid_lineage {
        degraded_reasons.push("invalid_entity_lineage".into());
    }
    push_page_geometry_reasons(std::slice::from_ref(&info), &mut degraded_reasons);
    let (size_kb, bytes_opt) = match out_path_opt {
        Some(out_path_str) => {
            let kb = publication::finish(
                pdf_doc,
                path,
                Path::new(out_path_str),
                std::slice::from_ref(&info),
                &pdf_layers,
                &doc,
                &mut degraded_reasons,
            )?;
            (kb, None)
        }
        None => {
            let bytes = publication::finalize_bytes(
                pdf_doc,
                std::slice::from_ref(&info),
                &pdf_layers,
                &doc,
                &mut degraded_reasons,
            )?;
            let kb = (bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
            (kb, Some(bytes))
        }
    };
    let missing_glyphs = info.missing_glyphs.clone();
    let bbox = Some(info.bbox);
    let degraded = !degraded_reasons.is_empty();
    Ok((
        PdfExportOutcome {
            ok: true,
            out_path: out_path_opt.unwrap_or("").to_string(),
            bbox,
            pages: vec![info],
            total_pages: 1,
            skipped_layouts: Vec::new(),
            size_kb,
            doc_cache_hit: doc_hit,
            missing_glyphs,
            font_source,
            degraded,
            degraded_reasons,
        },
        bytes_opt,
    ))
}

/// Export a revision-diff redline vector PDF directly into memory.
pub fn export_diff_redline_pdf_to_vec(
    opts: &RedlinePdfMemOpts<'_>,
) -> Result<(PdfExportOutcome, Vec<u8>), crate::CadError> {
    let built = build_diff_redline_pdf(opts)?;
    let (outcome, bytes) = finalize_diff_redline_pdf(built, Path::new(opts.path_b), None)?;
    let bytes = bytes.ok_or_else(|| crate::CadError::runtime("PDF bytes missing"))?;
    Ok((outcome, bytes))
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
    let opts = RedlinePdfMemOpts {
        path_b,
        layout: layout_arg,
        auto_rotate,
        theme: theme_str,
        revcloud_boxes,
        font_path,
    };
    let built = build_diff_redline_pdf(&opts).map_err(String::from)?;
    let (outcome, _) = finalize_diff_redline_pdf(built, Path::new(path_b), Some(out_path_str))
        .map_err(String::from)?;
    Ok(outcome)
}

#[cfg(test)]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::find(haystack, needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use acadrust::entities::Line;
    use acadrust::{DxfWriter, EntityType, Layer};

    #[test]
    fn model_semicircle_round_trips_as_an_arc_at_small_page_scale() {
        use crate::pdf_curves::PdfCurveMode;
        use crate::pdf_ingest::{load_single_pdf_page_for_export, PdfScaleMode};
        use acadrust::{entities::Arc as CadArc, Vector3};
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let bounds = (0., 0., 90000., 60000.);
        let radius = 400.;
        let arc = CadArc::from_center_radius_angles(
            Vector3::new(60000., 28000., 0.), radius, 0., std::f64::consts::PI,
        );
        doc.add_entity(EntityType::Arc(arc)).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(
            60000. - radius, 28000., 0., 60000. + radius, 28000., 0.,
        ))).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dxf = dir.path().join("semicircle.dxf");
        let pdf = dir.path().join("semicircle.pdf");
        DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
        export_pdf_impl(dxf.to_str().unwrap(), pdf.to_str().unwrap(), "Model", false,
            "bw", Some(bounds), None, None, false).unwrap();
        let pdf_doc = lopdf::Document::load(&pdf).unwrap();
        let ops = pdf_doc.get_and_decode_page_content(pdf_doc.get_pages()[&1]).unwrap();
        let mut endpoints = Vec::new();
        let mut start = None;
        let mut end = None;
        for op in &ops.operations {
            let point = |i: usize| [i, i + 1].map(|j| op.operands[j].as_float().unwrap());
            match op.operator.as_str() {
                "m" => start = Some(point(0)),
                "l" => end = Some(point(0)),
                "c" => end = Some(point(4)),
                "S" => endpoints.push((start.take().unwrap(), end.take().unwrap())),
                _ => {}
            }
        }
        assert_eq!(endpoints.len(), 2);
        assert_eq!(endpoints[0], (endpoints[1].1, endpoints[1].0));
        let page = PdfViewport::from_bbox(bounds, 0.);
        let scale = page.model_mm_per_paper_mm("Model", Some(1.)).unwrap();
        let imported = load_single_pdf_page_for_export(
            &pdf, 1, PdfScaleMode::Fixed(scale), PdfCurveMode::Native,
        ).unwrap();
        let actual = imported.doc.entities().find_map(|e| match e {
            EntityType::Arc(a) => Some(a),
            _ => None,
        }).expect("expected a native arc instead of six chords");
        let step = 1. / (page.scale * page_points::STEPS_PER_PT);
        assert!((actual.radius - radius).abs() <= step);
        assert!(actual.start_angle.cos() > 0. && actual.end_angle.cos() < 0.);
    }

    /// `$INSUNITS = 1` from an English template on a 5000 x 4000 mm room with a 900 mm door.
    pub(super) fn fake_inch_fixture() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/takeoff_bench/02_fake_inches_metric_mm.dxf")
    }

    #[test]
    fn model_units_agree_with_measure_on_template_and_real_headers() {
        let (mut doc, _) = crate::doc_loader::load_cad_doc(&fake_inch_fixture()).unwrap();
        assert_eq!(doc.header.insertion_units, 1);
        // Measure reads this drawing in millimetres (physical_sanity_fake_inches_to_mm).
        assert_eq!(ModelUnits::new(&doc).mm(), Some(1.));
        doc.header.insertion_units = 4;
        assert_eq!(ModelUnits::new(&doc).mm(), Some(1.));
        doc.header.insertion_units = 0;
        assert_eq!(ModelUnits::new(&doc).mm(), None);
        // A 36 in leaf is a real inch door, so the inch header holds.
        doc.header.insertion_units = 1;
        for entity in doc.entities_mut() {
            if let EntityType::Arc(arc) = entity {
                arc.radius = 36.;
            }
        }
        let inches = crate::scene_ir::resolve_drawing_units(&doc).to_mm;
        assert!(inches.is_some_and(|mm| (mm - 25.4).abs() < 1e-9));
        assert_eq!(ModelUnits::new(&doc).mm(), inches);
    }

    #[test]
    fn template_inch_header_exports_the_millimetres_measure_reads() {
        use crate::pdf_curves::PdfCurveMode;
        use crate::pdf_ingest::{load_single_pdf_page_for_export, PdfScaleMode};
        let dir = tempfile::tempdir().unwrap();
        let bounds = (-1000., -1500., 6000., 5000.);
        let export = |src: &Path, name: &str| {
            let pdf = dir.path().join(name);
            let out = export_pdf_impl(
                src.to_str().unwrap(), pdf.to_str().unwrap(), "Model", false, "bw",
                Some(bounds), None, None, false,
            ).unwrap();
            (pdf, out.pages[0].model_mm_per_paper_mm.unwrap())
        };
        // Controls without door evidence: the header is all there is, whatever it says.
        let control = |insunits: i16, name: &str| {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = insunits;
            doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 5000., 4000., 0.))).unwrap();
            let src = dir.path().join(format!("{name}.dxf"));
            DxfWriter::new(&doc).write_to_file(&src).unwrap();
            export(src.as_path(), format!("{name}.pdf").as_str()).1
        };
        let mm = control(4, "mm");
        let inch = control(1, "inch");
        assert!((inch / mm - 25.4).abs() < 1e-9, "{inch} / {mm}");

        let (pdf, fake) = export(fake_inch_fixture().as_path(), "fake.pdf");
        assert_eq!(fake, mm);
        let back = load_single_pdf_page_for_export(&pdf, 1, PdfScaleMode::Auto, PdfCurveMode::Native)
            .unwrap();
        assert_eq!(back.scale_source, "pdf_vp_measure");
        assert_eq!(back.doc.header.insertion_units, 4);
        assert!((back.scale_ratio.unwrap() / mm - 1.).abs() < 1e-6, "{:?}", back.scale_ratio);
    }

    #[test]
    fn circular_path_rejects_shear_and_off_page_arcs() {
        let page = PdfViewport::from_bbox((0., 0., 100., 100.), 0.);
        let mut arc = crate::transform::ProjectedArc {
            center: (50., 50.), u: (10., 0.), v: (0., -10.), start: 0., sweep: TAU / 2.,
        };
        let (_, length) = page.circular_path(arc).unwrap();
        assert_eq!(length, 10. * page.scale * arc.sweep);
        arc.v.0 = 1.;
        assert!(page.circular_path(arc).is_none());
        arc.v.0 = 0.;
        arc.center = (500., 500.);
        assert!(page.circular_path(arc).is_none());
    }

    #[test]
    fn pdf_wide_polyline_roundtrip_keeps_the_inner_loop() {
        use crate::pdf_curves::PdfCurveMode;
        use crate::pdf_ingest::{load_single_pdf_page_for_export, PdfScaleMode};
        use acadrust::{entities::LwPolyline, Vector2};

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let corners = [(0., 0.), (10000., 0.), (10000., 8000.), (0., 8000.), (0., 0.)];
        for edge in corners.windows(2) {
            let [(x0, y0), (x1, y1)] = [edge[0], edge[1]];
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0., x1, y1, 0.))).unwrap();
        }
        let mut inner = LwPolyline::from_points(vec![
            Vector2::new(1000., 1000.), Vector2::new(9000., 1000.),
            Vector2::new(9000., 7000.), Vector2::new(1000., 7000.),
        ]);
        inner.is_closed = true;
        inner.constant_width = 100.;
        doc.add_entity(EntityType::LwPolyline(inner)).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let dxf = dir.path().join("inner.dxf");
        let pdf = dir.path().join("inner.pdf");
        DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
        let exported = export_pdf_impl(
            dxf.to_str().unwrap(), pdf.to_str().unwrap(), "Model", false, "bw",
            Some((0., 0., 10000., 8000.)), None, None, false,
        ).unwrap();
        assert_eq!(exported.total_pages, 1);
        let viewport = PdfViewport::from_bbox((0., 0., 10000., 8000.), 0.);
        let points_per_inch = 72.0;
        let mm_per_inch = 25.4;
        let scale = points_per_inch / (viewport.scale * mm_per_inch);
        let parsed = lopdf::Document::load(&pdf).unwrap();
        let page = parsed.get_pages()[&1];
        let ops = parsed.get_and_decode_page_content(page).unwrap();
        let widths: Vec<_> = ops.operations.iter().filter(|op| op.operator == "w")
            .map(|op| op.operands[0].as_float().unwrap()).collect();
        assert!(widths.contains(&((100.0 * viewport.scale) as f32)), "{widths:?}");
        let imported = load_single_pdf_page_for_export(
            &pdf, 1, PdfScaleMode::Fixed(scale), PdfCurveMode::Native,
        ).unwrap();
        assert!(imported.doc.entities().any(|e| matches!(e,
            EntityType::LwPolyline(poly) if poly.is_closed && poly.vertices.len() == 4
        )));
        let scene = crate::scene_ir::build_normalized_scene(&imported.doc, "Model", &[]).unwrap();
        let loops = crate::scene_ir::compute_closed_loops_with_gap_tol(&scene, &[], None, None);
        assert_eq!(loops.rows.len(), 2);
        // Positions round to thousandths of a point. Bound area error by one
        // page grid step along both perimeters, in model millimetres.
        let grid_step = 1.0 / (viewport.scale * 1000.0);
        let perimeter = 2.0 * (10000.0 + 8000.0 + 8000.0 + 6000.0);
        let net = loops.total_net_area.unwrap();
        assert!((net - 32_000_000.0).abs() <= perimeter * grid_step, "{net}");
    }

    #[test]
    fn pdf_wide_polyline_preserves_the_fallbacks_and_raster_geometry() {
        use acadrust::{entities::LwPolyline, Vector2, Vector3};
        let mut poly = LwPolyline::from_points(vec![
            Vector2::new(0., 0.), Vector2::new(100., 0.), Vector2::new(100., 100.),
        ]);
        poly.constant_width = 4.;
        poly.vertices[0].bulge = 1.;
        let build = |poly: LwPolyline| {
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
            let path = Path::new("stroke.dxf");
            let prepared = PreparedLayout::prepare(&doc, path, "Model", false, false).unwrap();
            let opts = RichBuildOptions::default();
            let raster = crate::rich_ir::build_rich_scene_ir_prepared_with_font(
                &doc, path, &prepared, &opts, None,
            );
            let (vector, indices) = build_for_pdf(&doc, path, &prepared, &opts, None);
            (raster.primitives, vector.primitives, indices.geometric_strokes)
        };
        let (raster, vector, indices) = build(poly.clone());
        assert!(matches!(raster.as_slice(), [RichPrimitive::FilledContours { .. }]));
        assert_eq!(indices, [0]);
        assert!(matches!(vector.as_slice(),
            [RichPrimitive::StrokePolyline { pts, constant_width_world, closed: false, .. }]
            if *constant_width_world == 4.0 && pts.len() > 3
        ));
        let mut dashed = poly.clone();
        dashed.common.linetype = "DASHED".into();
        let (_, vector, indices) = build(dashed.clone());
        assert!(indices.is_empty());
        // PLINEGEN off: the arc and the line each start their own pattern (#1243).
        assert!(matches!(vector.as_slice(), [
            RichPrimitive::StrokePolyline { force_solid: false, closed: false, .. },
            RichPrimitive::StrokePolyline { force_solid: false, closed: false, .. },
        ]));
        dashed.plinegen = true;
        let (_, vector, indices) = build(dashed);
        assert!(indices.is_empty());
        assert!(matches!(vector.as_slice(), [RichPrimitive::StrokePolyline { force_solid: false, .. }]));
        let mut tilted = poly.clone();
        tilted.normal = Vector3::new(0., 1., 1.);
        let mut tapered = poly;
        tapered.constant_width = 0.;
        tapered.vertices[0].start_width = 4.;
        tapered.vertices[0].end_width = 2.;
        let (_, vector, indices) = build(tilted);
        assert!(indices.is_empty());
        assert!(matches!(vector.as_slice(), [RichPrimitive::FilledContours { .. }]));
        // The second segment of the tapered one has no width, so it is a line of its own.
        let (_, vector, indices) = build(tapered);
        assert!(indices.is_empty());
        assert!(matches!(vector.as_slice(), [
            RichPrimitive::FilledContours { .. },
            RichPrimitive::StrokePolyline { pts, constant_width_world, .. },
        ] if pts.len() == 2 && *constant_width_world == 0.0));
    }

    #[test]
    fn classic_polyline_widths_render_like_lwpolyline_widths() {
        use acadrust::entities::{polyline::Vertex2D, Polyline2D};
        use acadrust::Vector3;
        let heavy = |vertex_width: f64, default_width: f64| {
            let mut p = Polyline2D::new();
            p.start_width = default_width;
            p.end_width = default_width;
            for [x, y] in [[0., 0.], [100., 0.], [100., 50.]] {
                let mut v = Vertex2D::new(Vector3::new(x, y, 0.));
                v.start_width = vertex_width;
                v.end_width = vertex_width;
                p.vertices.push(v);
            }
            p
        };
        let build = |p: Polyline2D| {
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Polyline2D(Box::new(p))).unwrap();
            let path = Path::new("heavy.dxf");
            let prepared = PreparedLayout::prepare(&doc, path, "Model", false, false).unwrap();
            let opts = RichBuildOptions::default();
            let raster = crate::rich_ir::build_rich_scene_ir_prepared_with_font(
                &doc, path, &prepared, &opts, None,
            );
            let (vector, indices) = build_for_pdf(&doc, path, &prepared, &opts, None);
            (raster.primitives, vector.primitives, indices.geometric_strokes)
        };
        // Widths on each vertex, and the polyline's default widths when the vertices set none.
        // Like a uniform-width LWPOLYLINE, the raster fills the outline while the PDF keeps
        // the centerline as one geometric pen of that width.
        for wide in [heavy(10., 0.), heavy(0., 10.)] {
            let (raster, vector, indices) = build(wide);
            assert!(matches!(raster.as_slice(), [RichPrimitive::FilledContours { .. }]), "{raster:?}");
            assert_eq!(indices, [0]);
            assert!(matches!(vector.as_slice(),
                [RichPrimitive::StrokePolyline { constant_width_world, force_solid: true, .. }]
                if *constant_width_world == 10.0
            ), "{vector:?}");
        }
        let (raster, _, _) = build(heavy(0., 0.));
        assert!(matches!(raster.as_slice(), [RichPrimitive::StrokePolyline { constant_width_world, .. }] if *constant_width_world == 0.0), "{raster:?}");

        // In a PNG, the heavy polyline looks exactly like the LWPOLYLINE with the same widths.
        let dir = std::env::temp_dir().join(format!("cadpeek_heavy_widths_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut light = acadrust::entities::LwPolyline::from_points(vec![
            acadrust::Vector2::new(0., 0.), acadrust::Vector2::new(100., 0.), acadrust::Vector2::new(100., 50.),
        ]);
        for v in &mut light.vertices {
            v.start_width = 10.;
            v.end_width = 10.;
        }
        let png = |name: &str, e: EntityType| {
            let mut doc = CadDocument::new();
            doc.add_entity(e).unwrap();
            let dxf = dir.join(format!("{name}.dxf"));
            let out = dir.join(format!("{name}.png"));
            DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
            crate::render::render_file_impl(
                dxf.to_str().unwrap(), out.to_str().unwrap(), "Model", false, "light",
                Some((-20., -20., 120., 70.)), 400, 200, None,
            )
            .unwrap();
            fs::read(&out).unwrap()
        };
        let heavy_png = png("heavy", EntityType::Polyline2D(Box::new(heavy(10., 0.))));
        let light_png = png("light", EntityType::LwPolyline(light));
        let thin_png = png("thin", EntityType::Polyline2D(Box::new(heavy(0., 0.))));
        assert!(heavy_png == light_png, "a heavy polyline must render like the LWPOLYLINE");
        assert!(heavy_png != thin_png, "its widths must show");
        let _ = fs::remove_dir_all(&dir);
    }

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

        let layers_list = vec!["A-WALL".into(), "A-AXIS".into()];
        let res = export_pdf(&PdfExportOpts {
            path: dxf_p.to_str().unwrap(),
            out_path: pdf_p.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "color",
            bbox_opt: None,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            layers: Some(&layers_list),
            physical: false,
            stb_layers: None,
            shx_dir: None,
            lines_merge: false,
        })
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

        let parsed = lopdf::Document::load(&pdf_p).unwrap();
        let page = parsed.get_pages()[&1];
        let ops = parsed.get_and_decode_page_content(page).unwrap();
        let final_d_ops = ops.operations.iter().filter(|op| op.operator == "d").count();
        assert_eq!(
            final_d_ops, 1,
            "expected exactly 1 dashed stroke (REAL_DASHED) and 9 solid strokes, got {final_d_ops} dash ops"
        );

        let _ = fs::remove_file(&dxf_p);
        let _ = fs::remove_file(&pdf_p);
    }

    #[test]
    fn test_pdf_lines_have_three_decimals_and_tiny_ones_are_still_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let (dxf_p, pdf_p) = (dir.path().join("lines.dxf"), dir.path().join("lines.pdf"));
        let mut doc = CadDocument::new();
        for [x0, y0, x1, y1] in [
            [0.0, 0.0, 1_000_000.0, 333_333.3],
            [123_456.7, 100_000.0, 876_543.2, 690_000.1],
            // About 0.0003 pt long on the page.
            [500_000.0, 300_000.0, 500_000.3, 300_000.2],
        ] {
            let line = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&dxf_p).unwrap();
        let (src, dst) = (dxf_p.to_str().unwrap(), pdf_p.to_str().unwrap());
        export_pdf_impl(src, dst, "Model", false, "light", None, None, None, false).unwrap();

        let parsed = lopdf::Document::load(&pdf_p).unwrap();
        let content = parsed.get_and_decode_page_content(parsed.get_pages()[&1]).unwrap();
        let (mut strokes, mut points) = (Vec::new(), Vec::new());
        for op in &content.operations {
            match op.operator.as_str() {
                "m" | "l" => points.push([0, 1].map(|i| op.operands[i].as_float().unwrap())),
                "S" => strokes.push(std::mem::take(&mut points)),
                "f" => points.clear(),
                _ => {}
            }
        }
        assert_eq!(strokes.len(), 3, "{strokes:?}");
        let decimals = |v: &f32| v.to_string().split_once('.').map_or(0, |(_, d)| d.len());
        assert!(strokes[..2].iter().flatten().flatten().all(|v| decimals(v) <= 3), "{strokes:?}");
        assert_ne!(strokes[2][0], strokes[2][1], "the tiny line has no length left");
    }

    #[test]
    fn pdf_origin_preserves_distinct_subpixel_circle_radii() {
        use acadrust::entities::Circle;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("micro.dxf");
        let dst = dir.path().join("micro.pdf");
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10000., 10000., 0.))).unwrap();
        for x in [1000., 2000., 3000.] {
            for (y, radius) in [(1000., 0.5), (2000., 0.51)] {
                let c = Circle::from_center_radius(acadrust::Vector3::new(x, y, 0.), radius);
                doc.add_entity(EntityType::Circle(c)).unwrap();
            }
        }
        DxfWriter::new(&doc).write_to_file(&src).unwrap();
        export_pdf_impl(src.to_str().unwrap(), dst.to_str().unwrap(),
            "Model", false, "light", None, None, None, false).unwrap();
        let parsed = lopdf::Document::load(&dst).unwrap();
        let content = parsed.get_and_decode_page_content(parsed.get_pages()[&1]).unwrap();
        let mut forms = std::collections::HashMap::new();
        for op in content.operations.iter().filter(|op| op.operator == "Do") {
            *forms.entry(op.operands[0].as_name().unwrap()).or_insert(0) += 1;
        }
        assert_eq!(forms.len(), 2);
        assert!(forms.values().all(|&count| count == 3));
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

    #[test]
    fn test_sota_dwg_to_pdf_pdfshx2_cubics_plot_xobj_links_geo() {
        use acadrust::entities::{Arc, Ellipse, LwPolyline, LwVertex, Text};
        use acadrust::objects::{GeoData, Layout, ObjectType};
        use acadrust::tables::{BlockRecord, TextStyle};
        use acadrust::types::{Vector2, Vector3};

        let dir = tempfile::tempdir().unwrap();
        // 1. PDFSHX=2 + kurbo cubic Béziers + repeated shape Form XObject + Lines Merge (/BM /Darken)
        let dxf1 = dir.path().join("sota_main.dxf");
        let pdf1 = dir.path().join("sota_main.pdf");
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // Millimeters for /VP roundtrip height check
        fs::write(dir.path().join("simplex.shx"), acadrust::render::acadrust_shx()).unwrap();
        let mut ts = TextStyle::new("SHX_S");
        ts.font_file = "simplex.shx".to_string();
        let _ = doc.text_styles.add(ts);
        let mut txt = Text::with_value("VALVE-1234", Vector3::new(10.0, 20.0, 0.0));
        txt.height = 5.0;
        txt.style = "SHX_S".to_string();
        doc.add_entity(EntityType::Text(Box::new(txt))).unwrap();
        let mut multi_sp = Text::with_value("01   /   FLOOR PLAN", Vector3::new(10.0, 35.0, 0.0));
        multi_sp.height = 5.0;
        doc.add_entity(EntityType::Text(Box::new(multi_sp))).unwrap();
        let mut arc = Arc::default();
        arc.center = Vector3::new(50.0, 50.0, 0.0);
        arc.radius = 20.0;
        arc.start_angle = 0.0;
        arc.end_angle = std::f64::consts::FRAC_PI_2;
        doc.add_entity(EntityType::Arc(arc)).unwrap();
        let mut el = Ellipse::default();
        el.center = Vector3::new(90.0, 50.0, 0.0);
        el.major_axis = Vector3::new(18.0, 0.0, 0.0);
        el.minor_axis_ratio = 0.5;
        el.start_parameter = 0.0;
        el.end_parameter = std::f64::consts::TAU;
        doc.add_entity(EntityType::Ellipse(Box::new(el))).unwrap();
        for i in 0..6 {
            let ox = (i as f64) * 15.0;
            let mut lp = LwPolyline::new();
            lp.is_closed = true;
            lp.vertices = vec![
                LwVertex::new(Vector2::new(ox, 90.0)),
                LwVertex::new(Vector2::new(ox + 6.0, 90.0)),
                LwVertex::new(Vector2::new(ox + 3.0, 96.0)),
            ];
            doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
        }
        // Explicit GeoData (CGCS2000 / EPSG:4547 CM 114E) for ISO 32000-2 /Subtype /GEO
        let mut gd = GeoData::default();
        gd.handle = doc.allocate_handle();
        gd.version = 2;
        gd.coordinate_type = 2;
        gd.coordinate_system_definition = "PROJCS[\"CGCS2000 / 3-degree Gauss-Kruger CM 114E\",GEOGCS[\"China Geodetic Coordinate System 2000\",DATUM[\"China_2000\",SPHEROID[\"CGCS2000\",6378137,298.257222101]],PRIMEM[\"Greenwich\",0],UNIT[\"degree\",0.0174532925199433]],PROJECTION[\"Transverse_Mercator\"],PARAMETER[\"latitude_of_origin\",0],PARAMETER[\"central_meridian\",114],PARAMETER[\"scale_factor\",1],PARAMETER[\"false_easting\",500000],PARAMETER[\"false_northing\",0],UNIT[\"metre\",1],AUTHORITY[\"EPSG\",\"4547\"]]".to_string();
        gd.coordinate_system_wkt = gd.coordinate_system_definition.clone();
        gd.reference_point = Vector3::new(500_000.0, 3_000_000.0, 0.0);
        gd.design_point = Vector3::new(0.0, 0.0, 0.0);
        gd.horizontal_unit_scale = 1.0;
        gd.north_direction = Vector2::new(0.0, 1.0);
        doc.objects.insert(gd.handle, ObjectType::GeoData(Box::new(gd)));
        DxfWriter::new(&doc).write_to_file(&dxf1).unwrap();

        let res1 = export_pdf(&PdfExportOpts {
            path: dxf1.to_str().unwrap(),
            out_path: pdf1.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "light",
            bbox_opt: None,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            layers: None,
            physical: false,
            stb_layers: None,
            shx_dir: None,
            lines_merge: true,
        })
        .unwrap();
        assert!(res1.ok && res1.total_pages == 1);
        let b1 = fs::read(&pdf1).unwrap();
        let parsed = lopdf::Document::load_mem(&b1).unwrap();
        let ops = parsed.get_and_decode_page_content(parsed.get_pages()[&1]).unwrap();
        let cubic_cnt = ops.operations.iter().filter(|op| op.operator == "c").count();
        assert!(cubic_cnt >= 5, "expected smooth cubic Bezier 'c' ops for Arc/Ellipse, got {cubic_cnt}");
        assert!(find_subslice(&b1, b"/Subtype/Form").is_some() || find_subslice(&b1, b"/Subtype /Form").is_some(), "expected Form XObject for 6 identical triangles");
        assert!(find_subslice(&b1, b"/Darken").is_some(), "expected BlendMode::Darken for lines_merge");
        assert!(find_subslice(&b1, b"/Subtype/GEO").is_some() || find_subslice(&b1, b"/Subtype /GEO").is_some(), "expected ISO 32000-2 /Subtype /GEO");
        assert!(find_subslice(&b1, b"/GPTS").is_some(), "expected /GPTS coordinates");
        assert!(find_subslice(&b1, b"/Annot").is_none(), "PDFSHX=2 must NOT emit comment popup annotations");
        let mut in_3tr = false;
        let mut saw_3tr = false;
        let mut saw_3tr_text = false;
        for op in &ops.operations {
            match op.operator.as_str() {
                "Tr" => match op.operands.first().and_then(|o| o.as_i64().ok()) {
                    Some(3) => {
                        in_3tr = true;
                        saw_3tr = true;
                    }
                    Some(0) => in_3tr = false,
                    _ => {}
                },
                "Tj" | "TJ" if in_3tr => saw_3tr_text = true,
                _ => {}
            }
        }
        assert!(saw_3tr && saw_3tr_text, "PDFSHX=2 must keep '3 Tr' active across text drawing ops (not clobbered by '0 Tr')");
        let re_pdf = crate::pdf_ingest::load_single_pdf_page_for_export(
            &pdf1,
            1,
            crate::pdf_ingest::PdfScaleMode::Auto,
            crate::pdf_curves::PdfCurveMode::Native,
        )
        .unwrap();
        let valve_texts: Vec<&Text> = re_pdf
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Text(t) if t.value.contains("VALVE") => Some(t.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(valve_texts.len(), 1, "expected PDFSHX=2 'VALVE-1234' as 1 TEXT, got {valve_texts:?}");
        let valve_leftover_strokes = re_pdf
            .doc
            .entities()
            .filter(|e| match e {
                EntityType::Line(l) => {
                    l.start.x >= 8.0 && l.start.x <= 60.0 && l.start.y >= 18.0 && l.start.y <= 28.0
                }
                _ => false,
            })
            .count();
        assert_eq!(valve_leftover_strokes, 0, "3 Tr overlay must strip 100% of SHX strokes under 'VALVE-1234'");
        let floor_texts: Vec<&Text> = re_pdf
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Text(t) if t.value.contains("FLOOR") || t.value.contains("01") => Some(t.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(floor_texts.len(), 1, "expected multi-space title as 1 TEXT entity, got {floor_texts:?}");
        let h_err = (floor_texts[0].height - 5.0).abs() / 5.0;
        assert!(h_err < 0.005, "expected <0.5% text height drift, got {:.4}% (h={})", h_err * 100.0, floor_texts[0].height);
        let dejavu = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
        if Path::new(dejavu).is_file() {
            let pdf_dv = dir.path().join("sota_dejavu.pdf");
            export_pdf(&PdfExportOpts {
                path: dxf1.to_str().unwrap(),
                out_path: pdf_dv.to_str().unwrap(),
                layout: "Model",
                auto_rotate: false,
                theme: "light",
                bbox_opt: None,
                font_path: Some(dejavu),
                ctb_path: None,
                coord_grid: false,
                layers: None,
                physical: false,
                stb_layers: None,
                shx_dir: None,
                lines_merge: true,
            })
            .unwrap();
            let re_dv = crate::pdf_ingest::load_single_pdf_page_for_export(
                &pdf_dv,
                1,
                crate::pdf_ingest::PdfScaleMode::Auto,
                crate::pdf_curves::PdfCurveMode::Native,
            )
            .unwrap();
            let dv_floor = re_dv
                .doc
                .entities()
                .find_map(|e| match e {
                    EntityType::Text(t) if t.value.contains("FLOOR") => Some(t),
                    _ => None,
                })
                .expect("expected FLOOR text in DejaVuSans roundtrip");
            let dv_err = (dv_floor.height - 5.0).abs() / 5.0;
            assert!(dv_err < 0.005, "expected <0.5% DejaVuSans OS/2 v1 height drift, got {:.4}% (h={})", dv_err * 100.0, dv_floor.height);
        }

        // 2. Rotated (90 deg), margined, centered Layout plot
        let mut pdoc = CadDocument::new();
        let mut br = BlockRecord::new("*Paper_Space_Rot");
        br.handle = pdoc.allocate_handle();
        let br_h = br.handle;
        let _ = pdoc.block_records.add(br);
        let mut ly = Layout::new("A4_ROT");
        ly.handle = pdoc.allocate_handle();
        ly.block_record = br_h;
        ly.paper_width = 210.0;
        ly.paper_height = 297.0;
        ly.plot_paper_units = 1;
        ly.plot_rotation = 1;
        ly.plot_margin_left = 10.0;
        ly.plot_margin_right = 10.0;
        ly.plot_margin_top = 10.0;
        ly.plot_margin_bottom = 10.0;
        ly.plot_flags.plot_centered = true;
        ly.plot_type = 1;
        pdoc.objects.insert(ly.handle, ObjectType::Layout(Box::new(ly)));
        let pline = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
        let pl_h = pdoc.add_entity(EntityType::Line(pline)).unwrap();
        if let Some(ms) = pdoc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|&eh| eh != pl_h);
        }
        if let Some(ps) = pdoc.block_records.iter_mut().find(|b| b.handle == br_h) {
            ps.entity_handles.push(pl_h);
        }
        pdoc.get_entity_mut(pl_h).unwrap().common_mut().owner_handle = br_h;
        let dxf2 = dir.path().join("rot_plot.dxf");
        let pdf2 = dir.path().join("rot_plot.pdf");
        DxfWriter::new(&pdoc).write_to_file(&dxf2).unwrap();
        let res2 = export_pdf(&PdfExportOpts {
            path: dxf2.to_str().unwrap(),
            out_path: pdf2.to_str().unwrap(),
            layout: "A4_ROT",
            auto_rotate: false,
            theme: "light",
            bbox_opt: None,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            layers: None,
            physical: true,
            stb_layers: None,
            shx_dir: None,
            lines_merge: false,
        })
        .unwrap();
        let w_mm = (res2.pages[0].width_pt as f64) * 25.4 / 72.0;
        let h_mm = (res2.pages[0].height_pt as f64) * 25.4 / 72.0;
        assert!((w_mm - 297.0).abs() < 0.5 && (h_mm - 210.0).abs() < 0.5, "expected 90-deg rotated 297x210mm, got {w_mm}x{h_mm}");

        // 3. Multi-page sheet callout hyperlink (`2/A-103` -> page A-103)
        let mut ldoc = CadDocument::new();
        for i in 0..2 {
            let l = Line::from_coords((i as f64) * 100.0, 0.0, 0.0, (i as f64) * 100.0 + 50.0, 50.0, 0.0);
            ldoc.add_entity(EntityType::Line(l)).unwrap();
        }
        let callout = Text::with_value("DETAIL 2/A-103", Vector3::new(10.0, 10.0, 0.0));
        ldoc.add_entity(EntityType::Text(Box::new(callout))).unwrap();
        let dxf3 = dir.path().join("links.dxf");
        let pdf3 = dir.path().join("links.pdf");
        DxfWriter::new(&ldoc).write_to_file(&dxf3).unwrap();
        let frames = vec![
            ("A-101".to_string(), (0.0, 0.0, 60.0, 60.0)),
            ("A-103".to_string(), (100.0, 0.0, 160.0, 60.0)),
        ];
        let res3 = export_pdf_frames(dxf3.to_str().unwrap(), pdf3.to_str().unwrap(), "Model", false, "light", &frames, None, None).unwrap();
        assert_eq!(res3.total_pages, 2);
        let b3 = fs::read(&pdf3).unwrap();
        assert!(find_subslice(&b3, b"/Subtype/Link").is_some() || find_subslice(&b3, b"/Subtype /Link").is_some(), "expected cross-sheet /Subtype /Link annotation");
    }

    #[test]
    fn export_pdf_to_vec_and_redline_to_vec_produce_valid_pdfs() {
        let dir = tempfile::tempdir().unwrap();
        let dxf = dir.path().join("mem_sample.dxf");
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 200., 100., 0.))).unwrap();
        DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
        let dxf_s = dxf.to_string_lossy();

        let (pdf_out, pdf_bytes) = export_pdf_to_vec(&PdfExportMemOpts {
            path: &dxf_s,
            layout: "Model",
            auto_rotate: false,
            theme: "light",
            bbox_opt: None,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            layers: None,
            physical: false,
            stb_layers: None,
            shx_dir: None,
        })
        .unwrap();
        assert!(pdf_out.ok && pdf_out.out_path.is_empty() && pdf_out.total_pages == 1);
        assert!(pdf_bytes.starts_with(b"%PDF-"));
        let parsed = lopdf::Document::load_mem(&pdf_bytes).unwrap();
        assert_eq!(parsed.get_pages().len(), 1);

        let revcloud = [(20.0, 20.0, 80.0, 60.0, [220, 40, 40])];
        let (red_out, red_bytes) = export_diff_redline_pdf_to_vec(&RedlinePdfMemOpts {
            path_b: &dxf_s,
            layout: "Model",
            auto_rotate: false,
            theme: "light",
            revcloud_boxes: &revcloud,
            font_path: None,
        })
        .unwrap();
        assert!(red_out.ok && red_out.out_path.is_empty() && red_out.total_pages == 1);
        assert!(red_bytes.starts_with(b"%PDF-"));
        let red_parsed = lopdf::Document::load_mem(&red_bytes).unwrap();
        assert_eq!(red_parsed.get_pages().len(), 1);
    }
}
