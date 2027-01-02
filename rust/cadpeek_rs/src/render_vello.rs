//! Opt-in multi-threaded `vello_cpu 0.5.0` raster backend with automatic,
//! panic-safe fallback to `tiny-skia` (`#310` Phase 1).
//!
//! Consumes the exact same `RichSceneIR`, `PaletteLut`, `Viewport`, and
//! `ShxFontRegistry` as `render.rs`, rendering vector geometry and raster quads
//! directly into `tiny_skia::Pixmap`'s premultiplied RGBA8 buffer via
//! `vello_cpu::PixmapMut`, while reusing `RasterEmitter`'s SHX and TTF glyph
//! rasterizer (`LazyFont` + label de-confliction + halo + exact clip masks).

use std::fmt;
#[cfg(feature = "vello-experimental")]
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::str::FromStr;
#[cfg(feature = "vello-experimental")]
use std::sync::Arc;

use serde::Serialize;
#[cfg(feature = "vello-experimental")]
use tiny_skia::Color as SkColor;
#[cfg(feature = "vello-experimental")]
use vello_cpu::color::{AlphaColor, Srgb};
#[cfg(feature = "vello-experimental")]
use vello_cpu::kurbo::{Affine, BezPath, Cap, Circle, Join, Point, Rect, Shape, Stroke};
#[cfg(feature = "vello-experimental")]
use vello_cpu::peniko::{
    ColorStop, ColorStops, Extend, Fill, Gradient, ImageAlphaType, ImageQuality, ImageSampler,
    LinearGradientPosition, RadialGradientPosition,
};
#[cfg(feature = "vello-experimental")]
use vello_cpu::{
    Image, ImageSource, Level, Pixmap as VelloPixmap, PixmapMut, RasterizerSettings, RenderContext,
    RenderMode, RenderSettings, Resources, TargetInit,
};

use crate::render::RasterEmitter;
#[cfg(feature = "vello-experimental")]
use crate::render::{
    clamp_wide_stroke_mul, clip_polygon_f64, clip_segment_f64,
    for_each_clipped_run, resolve_ir_dash_vec, PixelProjector, ThemeMode,
};
#[cfg(feature = "vello-experimental")]
use crate::rich_ir::{
    clip_chain, GradientFillMeta, RichFillRule, RichPrimitive, StyleEntry,
};

/// Hard safety cap on canvas dimensions routed to `vello_cpu` (guards upstream `vello#2040`).
#[cfg(feature = "vello-experimental")]
pub const VELLO_MAX_CANVAS_DIM: u32 = 16_384;

/// Minimum `RichSceneIR` primitive count for [`RenderBackend::Auto`] to choose `vello_cpu`.
#[cfg(feature = "vello-experimental")]
pub const VELLO_AUTO_MIN_PRIMITIVES: usize = 10_000;

/// Maximum worker threads passed to `vello_cpu::RenderSettings` (guards upstream `vello#1798`).
#[cfg(feature = "vello-experimental")]
pub const VELLO_MAX_THREADS: usize = 8;

/// Maximum text / occluder interleaving segments before falling back to `tiny-skia`.
#[cfg(feature = "vello-experimental")]
const VELLO_MAX_INTERLEAVE_SEGMENTS: usize = 16;

/// Selectable 2D raster backend for CAD rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RenderBackend {
    /// Deterministic single-threaded `tiny-skia 0.12` (default, 100% backward compatible).
    #[default]
    TinySkia,
    /// Multi-threaded `vello_cpu 0.5.0` with hard dimension checks and `tiny-skia` fallback.
    Vello,
    /// Automatic routing: uses `vello_cpu` when canvas `<= 16_384` and primitives `>= 10_000`.
    Auto,
}

impl RenderBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TinySkia => "tiny-skia",
            Self::Vello => "vello",
            Self::Auto => "auto",
        }
    }
}

impl fmt::Display for RenderBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RenderBackend {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "tiny-skia" | "tiny_skia" | "tinyskia" => Ok(Self::TinySkia),
            #[cfg(feature = "vello-experimental")]
            "vello" | "vello-cpu" | "vello_cpu" => Ok(Self::Vello),
            #[cfg(not(feature = "vello-experimental"))]
            "vello" | "vello-cpu" | "vello_cpu" => Err(
                "renderer 'vello' requires the 'vello-experimental' Cargo feature (not bundled in default builds; use 'tiny-skia')"
                    .to_string(),
            ),
            #[cfg(feature = "vello-experimental")]
            "auto" => Ok(Self::Auto),
            #[cfg(not(feature = "vello-experimental"))]
            "auto" => Ok(Self::TinySkia),
            other => Err(format!(
                "invalid renderer '{other}' (expected 'tiny-skia', 'vello', or 'auto')"
            )),
        }
    }
}

/// Honest reason why a `vello_cpu` render request fell back to `tiny-skia`.
#[cfg(feature = "vello-experimental")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VelloFallbackReason {
    CanvasDimensionOutOfRange,
    InvertedClip,
    OversizedRasterImage,
    ComplexZOrderInterleave,
    PixmapBufferMismatch,
    Panicked,
}

#[cfg(feature = "vello-experimental")]
impl VelloFallbackReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CanvasDimensionOutOfRange => "canvas_dimension_out_of_range",
            Self::InvertedClip => "inverted_clip_unsupported",
            Self::OversizedRasterImage => "oversized_raster_image",
            Self::ComplexZOrderInterleave => "complex_zorder_interleave",
            Self::PixmapBufferMismatch => "pixmap_buffer_mismatch",
            Self::Panicked => "vello_cpu_panic_recovered",
        }
    }
}

/// Pure routing decision computed before allocating a `vello_cpu::RenderContext`.
#[cfg(feature = "vello-experimental")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveBackendDecision {
    pub try_vello: bool,
    pub fallback_reason: Option<VelloFallbackReason>,
}

/// Hard dimension gate required by `#310` before entering `vello_cpu`.
#[cfg(feature = "vello-experimental")]
#[inline]
pub const fn vello_canvas_dims_allowed(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= VELLO_MAX_CANVAS_DIM && height <= VELLO_MAX_CANVAS_DIM
}

/// Bounded thread count for `vello_cpu::RenderSettings` (`1..=8`, fallback `4`).
#[cfg(feature = "vello-experimental")]
#[inline]
pub fn vello_worker_threads() -> u16 {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, VELLO_MAX_THREADS) as u16)
        .unwrap_or(4)
}

/// Decide whether to execute the scene with `vello_cpu` or stay on `tiny-skia`.
#[cfg(feature = "vello-experimental")]
pub const fn select_effective_backend(
    requested: RenderBackend,
    width: u32,
    height: u32,
    primitive_count: usize,
) -> EffectiveBackendDecision {
    match requested {
        RenderBackend::TinySkia => EffectiveBackendDecision {
            try_vello: false,
            fallback_reason: None,
        },
        RenderBackend::Vello => {
            if vello_canvas_dims_allowed(width, height) {
                EffectiveBackendDecision {
                    try_vello: true,
                    fallback_reason: None,
                }
            } else {
                EffectiveBackendDecision {
                    try_vello: false,
                    fallback_reason: Some(VelloFallbackReason::CanvasDimensionOutOfRange),
                }
            }
        }
        RenderBackend::Auto => {
            if vello_canvas_dims_allowed(width, height)
                && primitive_count >= VELLO_AUTO_MIN_PRIMITIVES
            {
                EffectiveBackendDecision {
                    try_vello: true,
                    fallback_reason: None,
                }
            } else {
                EffectiveBackendDecision {
                    try_vello: false,
                    fallback_reason: None,
                }
            }
        }
    }
}

/// Render all `RichSceneIR` primitives into `emitter` using the requested backend,
/// returning `(effective_backend_name, optional_fallback_reason)`.
#[allow(dead_code)]
pub(crate) fn render_ir_with_backend<'a>(
    emitter: &mut RasterEmitter<'a, '_>,
    requested: RenderBackend,
) -> (&'static str, Option<String>) {
    render_ir_with_backend_composited(emitter, requested, false)
}

/// Like [`render_ir_with_backend`], optionally compositing over an existing canvas
/// (e.g. pre-rendered 3D Z-buffer triangles) via `TargetInit::SrcOver`.
#[cfg(not(feature = "vello-experimental"))]
pub(crate) fn render_ir_with_backend_composited<'a>(
    emitter: &mut RasterEmitter<'a, '_>,
    _requested: RenderBackend,
    _preserve_existing_canvas: bool,
) -> (&'static str, Option<String>) {
    emitter.emit_all();
    (RenderBackend::TinySkia.as_str(), None)
}

/// Like [`render_ir_with_backend`], optionally compositing over an existing canvas
/// (e.g. pre-rendered 3D Z-buffer triangles) via `TargetInit::SrcOver`.
#[cfg(feature = "vello-experimental")]
pub(crate) fn render_ir_with_backend_composited<'a>(
    emitter: &mut RasterEmitter<'a, '_>,
    requested: RenderBackend,
    preserve_existing_canvas: bool,
) -> (&'static str, Option<String>) {
    let (w, h) = (emitter.canvas.pixmap.width(), emitter.canvas.pixmap.height());
    let prim_count = emitter.canvas.ir.primitives.len();
    let decision = select_effective_backend(requested, w, h, prim_count);
    if !decision.try_vello {
        emitter.emit_all();
        return (
            RenderBackend::TinySkia.as_str(),
            decision.fallback_reason.map(|r| r.as_str().to_string()),
        );
    }

    if let Err(reason) = precheck_scene_for_vello(emitter) {
        emitter.emit_all();
        return (
            RenderBackend::TinySkia.as_str(),
            Some(reason.as_str().to_string()),
        );
    }

    let saved_bg = preserve_existing_canvas.then(|| emitter.canvas.pixmap.data().to_vec());
    let attempt = catch_unwind(AssertUnwindSafe(|| {
        render_scene_vello_inner(emitter, preserve_existing_canvas)
    }));
    match attempt {
        Ok(Ok(())) => (RenderBackend::Vello.as_str(), None),
        Ok(Err(reason)) => {
            reset_emitter_for_fallback(emitter, saved_bg.as_deref());
            emitter.emit_all();
            (
                RenderBackend::TinySkia.as_str(),
                Some(reason.as_str().to_string()),
            )
        }
        Err(_) => {
            reset_emitter_for_fallback(emitter, saved_bg.as_deref());
            emitter.emit_all();
            (
                RenderBackend::TinySkia.as_str(),
                Some(VelloFallbackReason::Panicked.as_str().to_string()),
            )
        }
    }
}

#[cfg(feature = "vello-experimental")]
fn reset_emitter_for_fallback(emitter: &mut RasterEmitter<'_, '_>, saved_bg: Option<&[u8]>) {
    if let Some(bytes) = saved_bg {
        let dst = emitter.canvas.pixmap.data_mut();
        if dst.len() == bytes.len() {
            dst.copy_from_slice(bytes);
        }
    } else {
        let bg = if emitter.canvas.lut.theme == ThemeMode::Dark {
            SkColor::from_rgba8(0, 0, 0, 255)
        } else {
            SkColor::from_rgba8(255, 255, 255, 255)
        };
        emitter.canvas.pixmap.fill(bg);
    }
    emitter.canvas.drawn = 0;
    emitter.canvas.text_drawn = 0;
    emitter.canvas.text_greeked = 0;
    if let Some((ref mut grid, _, _)) = emitter.canvas.label_occ {
        grid.fill(0);
    }
}

#[cfg(feature = "vello-experimental")]
const PENDING_TEXT_CHUNK: usize = 32;

#[cfg(feature = "vello-experimental")]
#[inline]
fn aabbs_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

#[cfg(feature = "vello-experimental")]
fn text_conservative_world_bbox(prim: &RichPrimitive, px_scale: f64) -> Option<[f64; 4]> {
    let RichPrimitive::PositionedText(d) = prim else {
        return None;
    };
    let h = d.height_world.abs().max(1e-4);
    let est_w = crate::estimate_cad_text_width(&d.text, h, d.width_factor);
    let halo_world = 4.0 / px_scale.max(1e-9);
    let pad = est_w.max(h * 2.5) * 1.35 + h * 1.5 + halo_world;
    let (ax, ay) = (d.anchor_world[0], d.anchor_world[1]);
    if !ax.is_finite() || !ay.is_finite() || !pad.is_finite() {
        return None;
    }
    Some([ax - pad, ay - pad, ax + pad, ay + pad])
}

#[cfg(feature = "vello-experimental")]
fn occluder_conservative_world_bbox(prim: &RichPrimitive, px_scale: f64) -> Option<[f64; 4]> {
    let [x0, y0, x1, y1] = prim.world_bbox()?;
    let pad = 2.0 / px_scale.max(1e-9);
    let bb = [x0 - pad, y0 - pad, x1 + pad, y1 + pad];
    bb.iter().all(|v| v.is_finite()).then_some(bb)
}

/// Godot-style overlap-aware painter's-order batching tracker shared by precheck & execution:
/// queued text only forces an interleaved GPU/raster flush when a later occluder
/// (`WipeoutMask`, `FilledContours`, `RasterQuad`) actually intersects a pending text AABB.
#[cfg(feature = "vello-experimental")]
struct TextOccluderTracker {
    px_scale: f64,
    pending_boxes: Vec<[f64; 4]>,
    chunk_aabbs: Vec<[f64; 4]>,
    has_unbounded_pending: bool,
    interleave_flushes: usize,
}

#[cfg(feature = "vello-experimental")]
impl TextOccluderTracker {
    fn new(px_scale: f64) -> Self {
        Self {
            px_scale: px_scale.max(1e-9),
            pending_boxes: Vec::new(),
            chunk_aabbs: Vec::new(),
            has_unbounded_pending: false,
            interleave_flushes: 0,
        }
    }

    fn clear_pending(&mut self) {
        self.pending_boxes.clear();
        self.chunk_aabbs.clear();
        self.has_unbounded_pending = false;
    }

    fn record_flush(&mut self) {
        self.interleave_flushes += 1;
        self.clear_pending();
    }

    fn observe_text(&mut self, prim: &RichPrimitive) {
        let Some(bb) = text_conservative_world_bbox(prim, self.px_scale) else {
            self.has_unbounded_pending = true;
            return;
        };
        let idx = self.pending_boxes.len();
        self.pending_boxes.push(bb);
        if idx % PENDING_TEXT_CHUNK == 0 {
            self.chunk_aabbs.push(bb);
        } else if let Some(chunk) = self.chunk_aabbs.last_mut() {
            chunk[0] = chunk[0].min(bb[0]);
            chunk[1] = chunk[1].min(bb[1]);
            chunk[2] = chunk[2].max(bb[2]);
            chunk[3] = chunk[3].max(bb[3]);
        }
    }

    fn observe_occluder_needs_flush(&mut self, prim: &RichPrimitive) -> bool {
        if self.pending_boxes.is_empty() && !self.has_unbounded_pending {
            return false;
        }
        if self.has_unbounded_pending {
            self.record_flush();
            return true;
        }
        let Some(occ_bb) = occluder_conservative_world_bbox(prim, self.px_scale) else {
            self.record_flush();
            return true;
        };
        let overlaps = self.chunk_aabbs.iter().enumerate().any(|(ci, &chunk_bb)| {
            if !aabbs_overlap(occ_bb, chunk_bb) {
                return false;
            }
            let start = ci * PENDING_TEXT_CHUNK;
            let end = (start + PENDING_TEXT_CHUNK).min(self.pending_boxes.len());
            self.pending_boxes[start..end]
                .iter()
                .any(|&tb| aabbs_overlap(occ_bb, tb))
        });
        if overlaps {
            self.record_flush();
        }
        overlaps
    }
}

#[cfg(feature = "vello-experimental")]
fn precheck_scene_for_vello(emitter: &RasterEmitter<'_, '_>) -> Result<(), VelloFallbackReason> {
    let (w, h) = (emitter.canvas.pixmap.width(), emitter.canvas.pixmap.height());
    if !vello_canvas_dims_allowed(w, h) {
        return Err(VelloFallbackReason::CanvasDimensionOutOfRange);
    }
    let ir = emitter.canvas.ir;
    let mut tracker = TextOccluderTracker::new(emitter.canvas.proj.px_scale());

    for prim in &ir.primitives {
        if let Some(cid) = prim.clip_id() {
            for id in clip_chain(&ir.clips, Some(cid)) {
                if ir.clips.get(id as usize).is_some_and(|c| c.inverted) {
                    return Err(VelloFallbackReason::InvertedClip);
                }
            }
        }
        match prim {
            RichPrimitive::RasterQuad(rq) => {
                if rq.spec.clip_inverted {
                    return Err(VelloFallbackReason::InvertedClip);
                }
                if rq.decoded.width > u32::from(u16::MAX)
                    || rq.decoded.height > u32::from(u16::MAX)
                {
                    return Err(VelloFallbackReason::OversizedRasterImage);
                }
                tracker.observe_occluder_needs_flush(prim);
            }
            RichPrimitive::WipeoutMask { .. } | RichPrimitive::FilledContours { .. } => {
                tracker.observe_occluder_needs_flush(prim);
            }
            RichPrimitive::PositionedText(pt) => {
                if !pt.text.is_empty()
                    && ir.styles.get(prim.style_id()).is_some_and(|s| s.alpha != 0)
                {
                    tracker.observe_text(prim);
                }
            }
            _ => {}
        }
        if tracker.interleave_flushes > VELLO_MAX_INTERLEAVE_SEGMENTS {
            return Err(VelloFallbackReason::ComplexZOrderInterleave);
        }
    }
    Ok(())
}

#[cfg(feature = "vello-experimental")]
struct VelloStrokeOpts<'a> {
    rgb: (u8, u8, u8),
    alpha: u8,
    width: f64,
    dash: Option<&'a [f32]>,
    force_butt_cap: bool,
}

#[cfg(feature = "vello-experimental")]
struct VelloDriver<'a> {
    ctx: RenderContext,
    resources: Resources,
    bg_color: AlphaColor<Srgb>,
    active_clip_id: Option<u32>,
    active_clip_depth: usize,
    active_clip_empty: bool,
    has_flushed_once: bool,
    has_pending_draws: bool,
    pending_text: Vec<&'a RichPrimitive>,
    tracker: TextOccluderTracker,
}

#[cfg(feature = "vello-experimental")]
impl<'a> VelloDriver<'a> {
    fn new(
        width: u16,
        height: u16,
        theme: ThemeMode,
        preserve_existing_canvas: bool,
        px_scale: f64,
    ) -> Self {
        let settings = RenderSettings {
            level: Level::try_detect().unwrap_or(Level::baseline()),
            num_threads: vello_worker_threads(),
        };
        let bg_color = if theme == ThemeMode::Dark {
            AlphaColor::from_rgba8(0, 0, 0, 255)
        } else {
            AlphaColor::from_rgba8(255, 255, 255, 255)
        };
        Self {
            ctx: RenderContext::new_with(width, height, settings),
            resources: Resources::new(),
            bg_color,
            active_clip_id: None,
            active_clip_depth: 0,
            active_clip_empty: false,
            has_flushed_once: preserve_existing_canvas,
            has_pending_draws: false,
            pending_text: Vec::new(),
            tracker: TextOccluderTracker::new(px_scale),
        }
    }

    fn clear_active_clip(&mut self) {
        for _ in 0..self.active_clip_depth {
            self.ctx.pop_clip();
        }
        self.active_clip_depth = 0;
        self.active_clip_id = None;
        self.active_clip_empty = false;
    }

    fn sync_clip(&mut self, clip_id: Option<u32>, emitter: &RasterEmitter<'_, '_>) -> bool {
        if self.active_clip_id == clip_id {
            return !self.active_clip_empty;
        }
        self.clear_active_clip();
        self.active_clip_id = clip_id;
        let Some(cid) = clip_id else {
            return true;
        };

        let proj = emitter.canvas.proj;
        let (pw, ph) = (proj.dims().0 as f64, proj.dims().1 as f64);
        let clip_rect = proj.clip_rect();
        let clips = &emitter.canvas.ir.clips;

        for id in clip_chain(clips, Some(cid)) {
            let Some(reg) = clips.get(id as usize) else {
                continue;
            };
            if reg.polygon_world.len() < 3 {
                continue;
            }
            let raw: Vec<(f64, f64)> = reg
                .polygon_world
                .iter()
                .map(|p| proj.to_px_f64(p[0], p[1]))
                .collect();
            let clipped = clip_polygon_f64(&raw, clip_rect);
            if clipped.len() < 3 {
                self.clear_active_clip();
                self.active_clip_id = Some(cid);
                self.active_clip_empty = true;
                return false;
            }
            let (mut bx0, mut by0, mut bx1, mut by1) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            let mut path = BezPath::new();
            for (idx, &(x, y)) in clipped.iter().enumerate() {
                bx0 = bx0.min(x);
                by0 = by0.min(y);
                bx1 = bx1.max(x);
                by1 = by1.max(y);
                if idx == 0 {
                    path.move_to(Point::new(x, y));
                } else {
                    path.line_to(Point::new(x, y));
                }
            }
            path.close_path();
            if bx1 < 0.0 || bx0 > pw || by1 < 0.0 || by0 > ph {
                self.clear_active_clip();
                self.active_clip_id = Some(cid);
                self.active_clip_empty = true;
                return false;
            }
            self.ctx.set_fill_rule(Fill::NonZero);
            self.ctx.push_clip_path(&path);
            self.active_clip_depth += 1;
        }
        true
    }

    fn flush_vectors_to_pixmap(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
    ) -> Result<(), VelloFallbackReason> {
        if self.has_flushed_once && !self.has_pending_draws {
            return Ok(());
        }
        self.clear_active_clip();
        self.ctx.flush();

        let (w, h) = (emitter.canvas.pixmap.width(), emitter.canvas.pixmap.height());
        let (Ok(w16), Ok(h16)) = (u16::try_from(w), u16::try_from(h)) else {
            return Err(VelloFallbackReason::CanvasDimensionOutOfRange);
        };
        let target_init = if self.has_flushed_once {
            TargetInit::SrcOver
        } else {
            TargetInit::Clear(self.bg_color)
        };
        let Some(target) = PixmapMut::new(w16, h16, emitter.canvas.pixmap.data_mut()) else {
            return Err(VelloFallbackReason::PixmapBufferMismatch);
        };
        self.ctx.render_with(
            target,
            &mut self.resources,
            RasterizerSettings {
                render_mode: RenderMode::OptimizeSpeed,
                target_init,
                ..RasterizerSettings::default()
            },
        );
        self.ctx.reset();
        self.has_flushed_once = true;
        self.has_pending_draws = false;
        Ok(())
    }

    fn flush_pending_text(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
    ) -> Result<(), VelloFallbackReason> {
        if self.pending_text.is_empty() {
            return Ok(());
        }
        self.tracker.clear_pending();
        self.flush_vectors_to_pixmap(emitter)?;
        for item in self.pending_text.drain(..) {
            emitter.emit_primitive(item);
        }
        Ok(())
    }

    fn build_stroke(opts: &VelloStrokeOpts<'_>) -> Stroke {
        let cap = if opts.force_butt_cap || opts.dash.is_some() {
            Cap::Butt
        } else {
            Cap::Round
        };
        let base = Stroke::new(opts.width)
            .with_caps(cap)
            .with_join(Join::Round)
            .with_miter_limit(4.0);
        match opts.dash {
            Some(d) if !d.is_empty() => base.with_dashes(0.0, d.iter().map(|&v| f64::from(v))),
            _ => base,
        }
    }

    fn stroke_world_pts(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
        pts: &[[f64; 2]],
        closed: bool,
        opts: &VelloStrokeOpts<'_>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let proj = emitter.canvas.proj;
        let clip_rect = proj.clip_rect();
        let paint = AlphaColor::<Srgb>::from_rgba8(opts.rgb.0, opts.rgb.1, opts.rgb.2, opts.alpha);
        let stroke = Self::build_stroke(opts);
        let mut drawn_chunks = 0usize;

        crate::fidelity_ext::for_each_polyline_chunk(pts, closed, 4096, |chunk, chunk_closed| {
            let raw: Vec<(f64, f64)> = chunk
                .iter()
                .map(|p| proj.to_px_f64(p[0], p[1]))
                .filter(|&(x, y)| x.is_finite() && y.is_finite())
                .collect();
            let mut path = BezPath::new();
            for_each_clipped_run(&raw, chunk_closed, clip_rect, |run, keep_closed| {
                path.move_to(Point::new(run[0].0, run[0].1));
                for &(px, py) in &run[1..] {
                    path.line_to(Point::new(px, py));
                }
                if keep_closed {
                    path.close_path();
                }
            });
            if !path.is_empty() {
                self.ctx.set_paint(paint);
                self.ctx.set_stroke(stroke.clone());
                self.ctx.stroke_path(&path);
                self.has_pending_draws = true;
                drawn_chunks += 1;
            }
        });
        emitter.canvas.drawn += drawn_chunks;
    }

    fn emit_circle(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
        center: [f64; 2],
        radius: f64,
        style: &StyleEntry,
        opts: (f32, bool, u8, f32),
    ) {
        let (width_mul, force_solid, stroke_alpha, base_lw) = opts;
        let r = radius.abs();
        let proj = emitter.canvas.proj;
        let r_px = r * proj.px_scale();
        if r_px < 0.25 && emitter.canvas.transparent_bg {
            return;
        }
        let rgb = emitter.canvas.lut.resolve_resolved(style.color);
        let dash = resolve_ir_dash_vec(
            emitter.canvas.ir,
            style,
            force_solid,
            None,
            proj.px_scale(),
            emitter.canvas.stroke_w,
        );
        let width = f64::from(
            (emitter.canvas.stroke_w * base_lw * width_mul).max(emitter.canvas.min_stroke_w),
        );
        let (cx_px, cy_px) = proj.to_px_f64(center[0], center[1]);
        let cr = proj.clip_rect();
        if cx_px.is_finite()
            && cy_px.is_finite()
            && r_px.is_finite()
            && r_px >= 0.25
            && cx_px - r_px >= cr[0]
            && cx_px + r_px <= cr[2]
            && cy_px - r_px >= cr[1]
            && cy_px + r_px <= cr[3]
        {
            let path = Circle::new(Point::new(cx_px, cy_px), r_px).to_path(0.1);
            let s_opts = VelloStrokeOpts {
                rgb,
                alpha: stroke_alpha,
                width,
                dash: dash.as_deref(),
                force_butt_cap: false,
            };
            self.ctx
                .set_paint(AlphaColor::<Srgb>::from_rgba8(rgb.0, rgb.1, rgb.2, stroke_alpha));
            self.ctx.set_stroke(Self::build_stroke(&s_opts));
            self.ctx.stroke_path(&path);
            self.has_pending_draws = true;
            emitter.canvas.drawn += 1;
            return;
        }
        let steps = ((r_px * std::f64::consts::TAU / 3.0).ceil() as usize).clamp(12, 72);
        let mut pts = Vec::with_capacity(steps);
        for s in 0..steps {
            let a = std::f64::consts::TAU * (s as f64) / (steps as f64);
            pts.push([center[0] + r * a.cos(), center[1] + r * a.sin()]);
        }
        self.stroke_world_pts(
            emitter,
            &pts,
            true,
            &VelloStrokeOpts {
                rgb,
                alpha: stroke_alpha,
                width,
                dash: dash.as_deref(),
                force_butt_cap: false,
            },
        );
    }

    fn emit_stroke_segments(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
        seg_data: &crate::rich_ir::StrokeSegmentsData,
        style: &StyleEntry,
        stroke_alpha: u8,
        base_lw: f32,
    ) {
        if seg_data.segments.is_empty() {
            return;
        }
        let proj = emitter.canvas.proj;
        let clip_rect = proj.clip_rect();
        let is_hatch = seg_data.hatch_clip_loops.is_some();
        let mut pushed_hatch_clip = false;

        if let Some((loops, rule)) = seg_data.hatch_clip_loops.as_ref() {
            let mut bpath = BezPath::new();
            for ring in loops {
                if ring.len() < 3 {
                    continue;
                }
                let raw: Vec<(f64, f64)> = ring
                    .iter()
                    .take(65536)
                    .map(|p| proj.to_px_f64(p[0], p[1]))
                    .collect();
                let clipped = clip_polygon_f64(&raw, clip_rect);
                if clipped.len() < 3 {
                    continue;
                }
                bpath.move_to(Point::new(clipped[0].0, clipped[0].1));
                for &(px, py) in &clipped[1..] {
                    bpath.line_to(Point::new(px, py));
                }
                bpath.close_path();
            }
            if bpath.is_empty() {
                return;
            }
            self.ctx.set_fill_rule(to_vello_fill(*rule));
            self.ctx.push_clip_path(&bpath);
            pushed_hatch_clip = true;
        }

        let rgb = emitter.canvas.lut.resolve_resolved(style.color);
        let dash = resolve_ir_dash_vec(
            emitter.canvas.ir,
            style,
            seg_data.force_solid,
            None,
            proj.px_scale(),
            emitter.canvas.stroke_w,
        );
        let alpha = if is_hatch { style.alpha } else { stroke_alpha };
        let eff_mul = if is_hatch {
            seg_data.width_mul
        } else {
            base_lw * seg_data.width_mul
        };
        let width = f64::from(if is_hatch {
            (emitter.canvas.stroke_w * eff_mul).max(0.45)
        } else {
            (emitter.canvas.stroke_w * eff_mul).max(emitter.canvas.min_stroke_w)
        });
        let stroke = Self::build_stroke(&VelloStrokeOpts {
            rgb,
            alpha,
            width,
            dash: dash.as_deref(),
            force_butt_cap: is_hatch,
        });
        let paint = AlphaColor::<Srgb>::from_rgba8(rgb.0, rgb.1, rgb.2, alpha);

        for chunk in seg_data.segments.chunks(4096) {
            let mut path = BezPath::new();
            for &(a, b) in chunk {
                let p0 = proj.to_px_f64(a[0], a[1]);
                let p1 = proj.to_px_f64(b[0], b[1]);
                if let Some((c0, c1)) = clip_segment_f64(p0, p1, clip_rect) {
                    path.move_to(Point::new(c0.0, c0.1));
                    path.line_to(Point::new(c1.0, c1.1));
                }
            }
            if !path.is_empty() {
                self.ctx.set_paint(paint);
                self.ctx.set_stroke(stroke.clone());
                self.ctx.stroke_path(&path);
                self.has_pending_draws = true;
                emitter.canvas.drawn += 1;
            }
        }
        if pushed_hatch_clip {
            self.ctx.pop_clip();
        }
    }

    fn emit_filled_contours(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
        contours: &[Vec<[f64; 2]>],
        rgba: (u8, u8, u8, u8),
        rule: RichFillRule,
        gradient: Option<&GradientFillMeta>,
    ) {
        let proj = emitter.canvas.proj;
        let clip_rect = proj.clip_rect();
        let mut path = BezPath::new();
        let (mut gx0, mut gy0, mut gx1, mut gy1) =
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);

        for ring in contours {
            if ring.len() < 3 {
                continue;
            }
            let raw: Vec<(f64, f64)> = ring
                .iter()
                .take(65536)
                .map(|p| proj.to_px_f64(p[0], p[1]))
                .collect();
            let clipped = clip_polygon_f64(&raw, clip_rect);
            if clipped.len() < 3 {
                continue;
            }
            for (idx, &(px, py)) in clipped.iter().enumerate() {
                gx0 = gx0.min(px);
                gy0 = gy0.min(py);
                gx1 = gx1.max(px);
                gy1 = gy1.max(py);
                if idx == 0 {
                    path.move_to(Point::new(px, py));
                } else {
                    path.line_to(Point::new(px, py));
                }
            }
            path.close_path();
        }
        if path.is_empty() {
            return;
        }

        let (red, green, blue, alpha) = rgba;
        let mut used_grad = false;
        if let Some(g) = gradient {
            if gx0 < gx1 && gy0 < gy1 {
                let stops: Vec<ColorStop> = g
                    .effective_stops()
                    .into_iter()
                    .map(|(pos, col)| {
                        let c = emitter.canvas.lut.resolve_fill_resolved(col);
                        ColorStop::from((pos, AlphaColor::<Srgb>::from_rgba8(c.0, c.1, c.2, alpha)))
                    })
                    .collect();
                let cx = (gx0 + gx1) * 0.5;
                let cy = (gy0 + gy1) * 0.5;
                let half = (((gx1 - gx0) * 0.5).hypot((gy1 - gy0) * 0.5)).max(1.0);
                let kind = if g.kind.is_radial() {
                    RadialGradientPosition::new(Point::new(cx, cy), half as f32).into()
                } else {
                    let ang_px = -(g.angle_rad + proj.extra_rot_rad());
                    let dx = ang_px.cos() * half;
                    let dy = ang_px.sin() * half;
                    LinearGradientPosition {
                        start: Point::new(cx - dx, cy - dy),
                        end: Point::new(cx + dx, cy + dy),
                    }
                    .into()
                };
                let grad = Gradient {
                    kind,
                    stops: ColorStops::from(stops.as_slice()),
                    extend: Extend::Pad,
                    ..Default::default()
                };
                self.ctx.set_paint(grad);
                used_grad = true;
            }
        }
        if !used_grad {
            self.ctx
                .set_paint(AlphaColor::<Srgb>::from_rgba8(red, green, blue, alpha));
        }
        self.ctx.set_fill_rule(to_vello_fill(rule));
        self.ctx.fill_path(&path);
        self.has_pending_draws = true;
        emitter.canvas.drawn += 1;
    }

    fn emit_raster_quad(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
        spec: &crate::rich_ir::raster_vpclip::RasterQuadSpec,
        decoded: &crate::rich_ir::raster_vpclip::DecodedRasterImage,
    ) -> Result<(), VelloFallbackReason> {
        let (Ok(w16), Ok(h16)) = (u16::try_from(decoded.width), u16::try_from(decoded.height))
        else {
            return Err(VelloFallbackReason::OversizedRasterImage);
        };
        if w16 == 0 || h16 == 0 {
            return Ok(());
        }
        let expected_len = usize::from(w16) * usize::from(h16) * 4;
        if decoded.rgba_premul.len() != expected_len {
            return Err(VelloFallbackReason::PixmapBufferMismatch);
        }

        let proj = emitter.canvas.proj;
        let img_w = f64::from(w16);
        let img_h = f64::from(h16);
        let Some(m) = spec.placement(decoded, |x, y| proj.to_px_f64(x, y)) else {
            return Ok(());
        };

        let mut pushed_quad_clip = false;
        if let Some(ref poly) = spec.clip_polygon {
            if poly.len() >= 3 {
                let raw: Vec<(f64, f64)> = poly.iter().map(|p| proj.to_px_f64(p[0], p[1])).collect();
                let clipped = clip_polygon_f64(&raw, proj.clip_rect());
                if clipped.len() < 3 {
                    return Ok(());
                }
                let mut cpath = BezPath::new();
                cpath.move_to(Point::new(clipped[0].0, clipped[0].1));
                for &(x, y) in &clipped[1..] {
                    cpath.line_to(Point::new(x, y));
                }
                cpath.close_path();
                self.ctx.set_fill_rule(Fill::NonZero);
                self.ctx.push_clip_path(&cpath);
                pushed_quad_clip = true;
            }
        }

        let mut vpix = VelloPixmap::new(w16, h16);
        vpix.data_as_u8_slice_mut()
            .copy_from_slice(&decoded.rgba_premul);
        vpix.set_may_have_transparency(true);
        let brush = Image {
            image: ImageSource::Pixmap(Arc::new(vpix)),
            sampler: ImageSampler {
                x_extend: Extend::Pad,
                y_extend: Extend::Pad,
                quality: ImageQuality::Medium,
                alpha: f32::from(spec.alpha) / 255.0,
            },
        };
        let _ = ImageAlphaType::AlphaPremultiplied;
        self.ctx.set_transform(Affine::new([m.a, m.c, m.b, m.d, m.tx, m.ty]));
        self.ctx.set_paint(brush);
        self.ctx.fill_rect(&Rect::new(0.0, 0.0, img_w, img_h));
        self.ctx.reset_transform();
        if pushed_quad_clip {
            self.ctx.pop_clip();
        }
        self.has_pending_draws = true;
        emitter.canvas.drawn += 1;
        Ok(())
    }

    fn emit_polyline_prim(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
        prim: &RichPrimitive,
        style: &StyleEntry,
        stroke_alpha: u8,
        base_lw: f32,
    ) {
        let RichPrimitive::StrokePolyline {
            pts,
            closed,
            width_mul,
            constant_width_world,
            force_solid,
            explicit_dash_px,
            ..
        } = prim
        else {
            return;
        };
        let rgb = emitter.canvas.lut.resolve_resolved(style.color);
        let is_wide = *constant_width_world > 1e-6;
        let (pw, ph) = emitter.canvas.proj.dims();
        let max_mul = (pw.max(ph) as f32 / emitter.canvas.stroke_w.max(0.2)).max(6.0);
        let eff_mul = if is_wide {
            let cw_px = (*constant_width_world * emitter.canvas.proj.px_scale()) as f32;
            clamp_wide_stroke_mul(
                cw_px / emitter.canvas.stroke_w.max(0.2),
                base_lw * *width_mul,
                max_mul,
            )
        } else {
            base_lw * *width_mul
        };
        let dash = resolve_ir_dash_vec(
            emitter.canvas.ir,
            style,
            *force_solid,
            *explicit_dash_px,
            emitter.canvas.proj.px_scale(),
            emitter.canvas.stroke_w,
        );
        let width = f64::from((emitter.canvas.stroke_w * eff_mul).max(emitter.canvas.min_stroke_w));
        self.stroke_world_pts(
            emitter,
            pts,
            *closed,
            &VelloStrokeOpts {
                rgb,
                alpha: stroke_alpha,
                width,
                dash: dash.as_deref(),
                force_butt_cap: is_wide,
            },
        );
    }

    fn emit_point_marker(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
        pos: [f64; 2],
        style: &StyleEntry,
        stroke_alpha: u8,
    ) {
        let rgb = emitter.canvas.lut.resolve_resolved(style.color);
        let d = 1.6 / emitter.canvas.proj.px_scale().max(1e-9);
        let width = f64::from((emitter.canvas.stroke_w * 0.75).max(emitter.canvas.min_stroke_w));
        let opts = VelloStrokeOpts {
            rgb,
            alpha: stroke_alpha,
            width,
            dash: None,
            force_butt_cap: false,
        };
        self.stroke_world_pts(emitter, &[[pos[0] - d, pos[1]], [pos[0] + d, pos[1]]], false, &opts);
        self.stroke_world_pts(emitter, &[[pos[0], pos[1] - d], [pos[0], pos[1] + d]], false, &opts);
    }

    fn emit_primitive(
        &mut self,
        emitter: &mut RasterEmitter<'_, '_>,
        prim: &'a RichPrimitive,
    ) -> Result<(), VelloFallbackReason> {
        let Some(style) = emitter.canvas.ir.styles.get(prim.style_id()) else {
            return Ok(());
        };
        let is_occluder = matches!(
            prim,
            RichPrimitive::WipeoutMask { .. }
                | RichPrimitive::FilledContours { .. }
                | RichPrimitive::RasterQuad(_)
        );
        if is_occluder && self.tracker.observe_occluder_needs_flush(prim) {
            self.flush_pending_text(emitter)?;
        }
        let clip_id = prim.clip_id();
        if !self.sync_clip(clip_id, emitter) {
            return Ok(());
        }

        let base_lw = emitter.canvas.lut.effective_lw_mul(style);
        let stroke_alpha = if emitter.canvas.respect_stroke_alpha {
            style.alpha
        } else {
            255
        };

        match prim {
            RichPrimitive::StrokePolyline { .. } => {
                self.emit_polyline_prim(emitter, prim, style, stroke_alpha, base_lw);
            }
            RichPrimitive::Circle {
                center,
                radius,
                width_mul,
                force_solid,
                ..
            } => {
                self.emit_circle(
                    emitter,
                    *center,
                    *radius,
                    style,
                    (*width_mul, *force_solid, stroke_alpha, base_lw),
                );
            }
            RichPrimitive::StrokeSegments(seg_data) => {
                self.emit_stroke_segments(emitter, seg_data.as_ref(), style, stroke_alpha, base_lw);
            }
            RichPrimitive::FilledContours {
                contours,
                fill_rule,
                use_fill_palette,
                alpha_override,
                gradient,
                ..
            } => {
                let rgb = if *use_fill_palette {
                    emitter.canvas.lut.resolve_fill_resolved(style.color)
                } else {
                    emitter.canvas.lut.resolve_resolved(style.color)
                };
                let alpha = alpha_override.unwrap_or(style.alpha);
                self.emit_filled_contours(
                    emitter,
                    contours,
                    (rgb.0, rgb.1, rgb.2, alpha),
                    *fill_rule,
                    gradient.as_deref(),
                );
            }
            RichPrimitive::WipeoutMask { polygon, .. } => {
                let rgba = if emitter.canvas.lut.theme == ThemeMode::Dark {
                    (0, 0, 0, 255)
                } else {
                    (255, 255, 255, 255)
                };
                self.emit_filled_contours(
                    emitter,
                    std::slice::from_ref(polygon),
                    rgba,
                    RichFillRule::EvenOdd,
                    None,
                );
            }
            RichPrimitive::RasterQuad(rq) => {
                self.emit_raster_quad(emitter, &rq.spec, &rq.decoded)?;
            }
            RichPrimitive::PointMarker { pos, .. } => {
                self.emit_point_marker(emitter, *pos, style, stroke_alpha);
            }
            RichPrimitive::PositionedText(pt) => {
                // Keep SHX strokes and TTF fallback spans in the same clipped placement.
                if !pt.text.is_empty() && style.alpha != 0 {
                    self.tracker.observe_text(prim);
                    self.pending_text.push(prim);
                }
            }
        }
        Ok(())
    }
}

#[cfg(feature = "vello-experimental")]
#[inline]
const fn to_vello_fill(rule: RichFillRule) -> Fill {
    match rule {
        RichFillRule::EvenOdd => Fill::EvenOdd,
        RichFillRule::Winding => Fill::NonZero,
    }
}

#[cfg(feature = "vello-experimental")]
fn render_scene_vello_inner<'a>(
    emitter: &mut RasterEmitter<'a, '_>,
    preserve_existing_canvas: bool,
) -> Result<(), VelloFallbackReason> {
    let (w, h) = (emitter.canvas.pixmap.width(), emitter.canvas.pixmap.height());
    let (Ok(w16), Ok(h16)) = (u16::try_from(w), u16::try_from(h)) else {
        return Err(VelloFallbackReason::CanvasDimensionOutOfRange);
    };
    let primitives: &'a [RichPrimitive] = &emitter.canvas.ir.primitives;
    let mut driver = VelloDriver::new(
        w16,
        h16,
        emitter.canvas.lut.theme,
        preserve_existing_canvas,
        emitter.canvas.proj.px_scale(),
    );
    for prim in primitives {
        driver.emit_primitive(emitter, prim)?;
    }
    driver.flush_vectors_to_pixmap(emitter)?;
    driver.flush_pending_text(emitter)?;
    Ok(())
}

#[cfg(all(test, feature = "vello-experimental"))]
mod tests {
    use super::*;
    use crate::render::{render_scene, RenderSceneOpts};
    use acadrust::entities::{Circle as AcadCircle, Line, Text};
    use acadrust::{CadDocument, Color, DxfWriter, EntityType, Vector3};
    use std::path::Path;

    #[test]
    fn render_backend_from_str_parses_and_rejects_invalid() {
        assert_eq!("tiny-skia".parse::<RenderBackend>().unwrap(), RenderBackend::TinySkia);
        assert_eq!("TINY_SKIA".parse::<RenderBackend>().unwrap(), RenderBackend::TinySkia);
        assert_eq!("vello".parse::<RenderBackend>().unwrap(), RenderBackend::Vello);
        assert_eq!("Vello-CPU".parse::<RenderBackend>().unwrap(), RenderBackend::Vello);
        assert_eq!("auto".parse::<RenderBackend>().unwrap(), RenderBackend::Auto);
        assert_eq!(RenderBackend::default(), RenderBackend::TinySkia);
        assert!("vulkan".parse::<RenderBackend>().is_err());
        assert!("".parse::<RenderBackend>().is_err());
    }

    #[test]
    fn vello_canvas_dim_guard_and_auto_routing() {
        assert!(!vello_canvas_dims_allowed(0, 100));
        assert!(!vello_canvas_dims_allowed(100, 0));
        assert!(vello_canvas_dims_allowed(1, 1));
        assert!(vello_canvas_dims_allowed(16_384, 16_384));
        assert!(!vello_canvas_dims_allowed(16_385, 100));
        assert!(!vello_canvas_dims_allowed(100, 65_409));

        // Explicit Vello on out-of-range canvas degrades cleanly without panic.
        let d_oob = select_effective_backend(RenderBackend::Vello, 20_000, 1_000, 50_000);
        assert!(!d_oob.try_vello);
        assert_eq!(
            d_oob.fallback_reason,
            Some(VelloFallbackReason::CanvasDimensionOutOfRange)
        );

        // Auto routes below threshold to tiny-skia, >=10_000 to vello, >16_384 to tiny-skia.
        let d_small = select_effective_backend(RenderBackend::Auto, 1200, 900, 9_999);
        assert!(!d_small.try_vello);
        assert_eq!(d_small.fallback_reason, None);

        let d_large = select_effective_backend(RenderBackend::Auto, 1200, 900, 10_000);
        assert!(d_large.try_vello);
        assert_eq!(d_large.fallback_reason, None);

        let d_auto_oob = select_effective_backend(RenderBackend::Auto, 16_385, 1200, 50_000);
        assert!(!d_auto_oob.try_vello);
        assert_eq!(d_auto_oob.fallback_reason, None);

        let threads = vello_worker_threads();
        assert!((1..=VELLO_MAX_THREADS as u16).contains(&threads));
    }

    fn compare_png_pixels(path_a: &Path, path_b: &Path) -> ((u32, u32), (u32, u32), f64, f64, f64) {
        let img_a = image::open(path_a).expect("open tiny-skia png").to_rgb8();
        let img_b = image::open(path_b).expect("open vello png").to_rgb8();
        let dims_a = img_a.dimensions();
        let dims_b = img_b.dimensions();
        let raw_a = img_a.as_raw();
        let raw_b = img_b.as_raw();
        let n_px = (dims_a.0 as usize) * (dims_a.1 as usize);
        let mut sum_abs = 0u64;
        let mut non_bg_a = 0usize;
        let mut non_bg_b = 0usize;
        for (pa, pb) in raw_a.chunks_exact(3).zip(raw_b.chunks_exact(3)) {
            if pa[0] < 250 || pa[1] < 250 || pa[2] < 250 {
                non_bg_a += 1;
            }
            if pb[0] < 250 || pb[1] < 250 || pb[2] < 250 {
                non_bg_b += 1;
            }
            sum_abs += pa[0].abs_diff(pb[0]) as u64
                + pa[1].abs_diff(pb[1]) as u64
                + pa[2].abs_diff(pb[2]) as u64;
        }
        let mean_rgb_abs = (sum_abs as f64) / ((n_px * 3).max(1) as f64);
        let cov_a = (non_bg_a as f64) / (n_px.max(1) as f64);
        let cov_b = (non_bg_b as f64) / (n_px.max(1) as f64);
        (dims_a, dims_b, cov_a, cov_b, mean_rgb_abs)
    }

    #[test]
    fn vello_parity_against_tiny_skia_on_public_dwg_and_synthetic() {
        let tmp = tempfile::tempdir().expect("tempdir");

        // 1. Synthetic DXF with lines, circles, colors, and text
        let mut doc = CadDocument::new();
        for i in 0..10 {
            let mut l = Line::new();
            l.start = Vector3::new(0.0, i as f64 * 10.0, 0.0);
            l.end = Vector3::new(100.0, i as f64 * 10.0, 0.0);
            l.common.color = Color::Index(((i % 6) + 1) as u8);
            doc.add_entity(EntityType::Line(l)).expect("add line");
        }
        let mut c = AcadCircle::new();
        c.center = Vector3::new(50.0, 45.0, 0.0);
        c.radius = 25.0;
        c.common.color = Color::Index(3);
        doc.add_entity(EntityType::Circle(c)).expect("add circle");
        let mut t = Text::with_value("CAD-310", Vector3::new(15.0, 20.0, 0.0));
        t.height = 8.0;
        t.common.color = Color::Index(7);
        doc.add_entity(EntityType::Text(Box::new(t))).expect("add text");

        let syn_dxf = tmp.path().join("synthetic.dxf");
        DxfWriter::new(&doc)
            .write_to_file(&syn_dxf)
            .expect("write dxf");

        let syn_skia = tmp.path().join("syn_skia.png");
        let syn_vello = tmp.path().join("syn_vello.png");
        fn make_opts<'a>(
            src: &'a Path,
            out: &'a Path,
            layout: &'a str,
            renderer: RenderBackend,
        ) -> RenderSceneOpts<'a> {
            RenderSceneOpts {
                path: src.to_str().unwrap(),
                out_path: out.to_str().unwrap(),
                layout,
                auto_rotate: true,
                theme: "color",
                bbox_override: None,
                max_px: 800,
                max_kb: 0,
                font_path: None,
                ctb_path: None,
                coord_grid: false,
                revcloud_boxes: &[],
                shx_dir: None,
                layers: None,
                labels_path: None,
                allow_labels_overwrite: false,
                renderer,
            }
        }

        let (out_sk, _) =
            render_scene(&make_opts(&syn_dxf, &syn_skia, "Model", RenderBackend::TinySkia))
                .expect("skia");
        let (out_ve, _) =
            render_scene(&make_opts(&syn_dxf, &syn_vello, "Model", RenderBackend::Vello))
                .expect("vello");
        assert_eq!(out_sk.render_backend.as_deref(), Some("tiny-skia"));
        assert_eq!(out_ve.render_backend.as_deref(), Some("vello"));
        assert_eq!(out_ve.render_backend_fallback, None);
        assert_eq!((out_sk.width, out_sk.height), (out_ve.width, out_ve.height));
        assert_eq!(out_sk.drawn_primitives, out_ve.drawn_primitives);
        let (da, db, cov_a, cov_b, mean_abs) = compare_png_pixels(&syn_skia, &syn_vello);
        assert_eq!(da, db);
        assert!(cov_a > 0.01 && cov_b > 0.01, "non-empty coverage: {cov_a} vs {cov_b}");
        assert!(
            mean_abs < 3.0,
            "synthetic mean_rgb_abs too high: {mean_abs:.3} (cov {cov_a:.4} vs {cov_b:.4})"
        );
        eprintln!(
            "[vello-parity] synthetic: dims={da:?} cov_skia={cov_a:.4} cov_vello={cov_b:.4} mean_rgb_abs={mean_abs:.4}"
        );

        // 2. Real public DWG fixture (`canteen.dwg` contains 3DSOLIDs and >16 text/fill
        //    z-order interleaves, so Vello either composites natively or delegates cleanly to
        //    tiny-skia with explicit `complex_zorder_interleave` disclosure and identical pixels.)
        let canteen = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/public_dwgs/canteen.dwg");
        if canteen.is_file() {
            let can_skia = tmp.path().join("canteen_skia.png");
            let can_vello = tmp.path().join("canteen_vello.png");
            let t0 = std::time::Instant::now();
            let (c_sk, _) =
                render_scene(&make_opts(&canteen, &can_skia, "auto", RenderBackend::TinySkia))
                    .expect("canteen skia");
            let ms_sk = t0.elapsed().as_millis();
            let t1 = std::time::Instant::now();
            let (c_ve, _) =
                render_scene(&make_opts(&canteen, &can_vello, "auto", RenderBackend::Vello))
                    .expect("canteen vello");
            let ms_ve = t1.elapsed().as_millis();
            assert!(
                matches!(
                    (c_ve.render_backend.as_deref(), c_ve.render_backend_fallback.as_deref()),
                    (Some("vello"), None)
                        | (
                            Some("tiny-skia"),
                            Some("zbuf_3d_solids" | "complex_zorder_interleave")
                        )
                ),
                "unexpected backend fallback: {:?} / {:?}",
                c_ve.render_backend,
                c_ve.render_backend_fallback
            );
            assert_eq!((c_sk.width, c_sk.height), (c_ve.width, c_ve.height));
            let (cda, cdb, ccov_a, ccov_b, cmean_abs) = compare_png_pixels(&can_skia, &can_vello);
            assert_eq!(cda, cdb);
            assert!(
                ccov_a > 0.01 && ccov_b > 0.01,
                "canteen coverage too low: {ccov_a} vs {ccov_b}"
            );
            assert!(
                cmean_abs < 3.0,
                "canteen.dwg mean_rgb_abs too high: {cmean_abs:.3} (cov {ccov_a:.4} vs {ccov_b:.4})"
            );
            eprintln!(
                "[vello-parity] canteen.dwg: dims={cda:?} prims={} cov_skia={ccov_a:.4} cov_vello={ccov_b:.4} mean_rgb_abs={cmean_abs:.4} skia_ms={ms_sk} vello_ms={ms_ve} backend={:?}",
                c_sk.drawn_primitives,
                c_ve.render_backend
            );
        }

        // 3. Pure 2D public DWG fixture (`blocks_and_tables_-_metric.dwg`) asserts native Vello path.
        let metric_2d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/public_dwgs/blocks_and_tables_-_metric.dwg");
        if metric_2d.is_file() {
            let m_skia = tmp.path().join("metric_skia.png");
            let m_vello = tmp.path().join("metric_vello.png");
            let (m_sk, _) =
                render_scene(&make_opts(&metric_2d, &m_skia, "auto", RenderBackend::TinySkia))
                    .expect("metric skia");
            let (m_ve, _) =
                render_scene(&make_opts(&metric_2d, &m_vello, "auto", RenderBackend::Vello))
                    .expect("metric vello");
            assert_eq!(m_ve.render_backend.as_deref(), Some("vello"));
            assert_eq!(m_ve.render_backend_fallback, None);
            assert_eq!((m_sk.width, m_sk.height), (m_ve.width, m_ve.height));
            let (mda, mdb, mcov_a, mcov_b, mmean_abs) = compare_png_pixels(&m_skia, &m_vello);
            assert_eq!(mda, mdb);
            assert!(mcov_a > 0.01 && mcov_b > 0.01);
            assert_eq!(m_sk.text_drawn, m_ve.text_drawn);
            eprintln!("[vello-parity] metric text={} mean_rgb_abs={mmean_abs:.4}", m_sk.text_drawn);
            assert!(mmean_abs < 3.0, "metric 2D mean_rgb_abs={mmean_abs:.3}");
        }
    }

    #[test]
    fn vello_falls_back_cleanly_on_inverted_clip_without_partial_frame() {
        use crate::render::{PaletteLut, RenderResources, Viewport};
        use crate::rich_ir::{build_rich_scene_ir, ClipRegion};
        use std::collections::HashMap;
        use tiny_skia::Pixmap;

        let mut doc = CadDocument::new();
        let mut l = Line::new();
        l.start = Vector3::new(0.0, 50.0, 0.0);
        l.end = Vector3::new(100.0, 50.0, 0.0);
        l.common.color = Color::Index(1);
        doc.add_entity(EntityType::Line(l)).expect("add line");

        let mut ir = build_rich_scene_ir(
            &doc,
            Path::new("synthetic_inverted_clip.dxf"),
            "Model",
            false,
            None,
        )
        .expect("build rich scene ir");
        ir.clips.push(ClipRegion {
            polygon_world: vec![[20.0, 20.0], [80.0, 20.0], [80.0, 80.0], [20.0, 80.0]],
            inverted: true,
            parent_clip: None,
        });
        let clip_idx = (ir.clips.len() - 1) as u32;
        for prim in &mut ir.primitives {
            if let RichPrimitive::StrokePolyline { clip_id, .. } = prim {
                *clip_id = Some(clip_idx);
            }
        }

        let vp = Viewport::new((0.0, 0.0, 100.0, 100.0), 128, 0.0);
        let lut = PaletteLut::new_with_ctb(ThemeMode::Light, None);
        let shx = crate::render::cached_shx_registry(None);
        let mut pix = Pixmap::new(vp.width, vp.height).expect("pixmap");
        pix.fill(SkColor::WHITE);
        let mut cache = HashMap::new();
        let mut emitter = RasterEmitter::new(
            RenderResources {
                ir: &ir,
                lut: &lut,
                shx_registry: &shx,
                font: None,
            },
            &vp,
            pix,
            &mut cache,
            false,
        );

        let (used, fallback) = render_ir_with_backend(&mut emitter, RenderBackend::Vello);
        assert_eq!(used, "tiny-skia");
        assert_eq!(fallback.as_deref(), Some("inverted_clip_unsupported"));
        assert!(emitter.canvas.drawn >= 1);
    }

    #[test]
    fn vello_overlap_aware_batching_unlocks_disjoint_interleaves_and_preserves_overlap() {
        use crate::render::{PaletteLut, RenderResources, Viewport};
        use crate::rich_ir::{PositionedTextData, ResolvedColor, RichFillRule, RichSceneIR, StyleTable};
        use tiny_skia::Pixmap;

        let doc = CadDocument::new();
        let mut base = crate::rich_ir::build_rich_scene_ir(
            &doc,
            Path::new("vello_batching.dxf"),
            "Model",
            false,
            None,
        )
        .expect("empty scene");
        let mut styles = StyleTable::new();
        let text_st = styles.intern_ref(
            "0",
            ResolvedColor::Aci(1),
            255,
            None,
            "continuous",
            StyleEntry::encode_lt_scale(1.0),
        );
        let fill_st = styles.intern_ref(
            "0",
            ResolvedColor::Aci(3),
            255,
            None,
            "continuous",
            StyleEntry::encode_lt_scale(1.0),
        );
        base.styles = styles;

        // 1. 40 alternating DISJOINT (text, filled rect) pairs (> VELLO_MAX_INTERLEAVE_SEGMENTS=16):
        //    must stay cleanly on native Vello with zero fallback!
        let mut disjoint_ir: RichSceneIR = base.clone();
        for i in 0..40 {
            let x = 20.0 + (i as f64) * 30.0;
            disjoint_ir.primitives.push(RichPrimitive::PositionedText(Box::new(
                PositionedTextData {
                    text: format!("T{i}"),
                    anchor_world: [x, 20.0],
                    height_world: 4.0,
                    width_factor: 0.85,
                    rotation_rad: 0.0,
                    align_x: 0.0,
                    align_y: 0.0,
                    underlined: false,
                    primary_font: String::new(),
                    big_font: String::new(),
                    etype: "TEXT",
                    handle: None,
                    is_label: true,
                    label_group: None,
                    group_full_text: None,
                    group_anchor_world: None,
                    style: text_st,
                    clip_id: None,
                },
            )));
            disjoint_ir.primitives.push(RichPrimitive::FilledContours {
                contours: vec![vec![
                    [x, 80.0],
                    [x + 15.0, 80.0],
                    [x + 15.0, 95.0],
                    [x, 95.0],
                ]],
                fill_rule: RichFillRule::EvenOdd,
                use_fill_palette: false,
                alpha_override: None,
                gradient: None,
                style: fill_st,
                clip_id: None,
            });
        }

        let vp = Viewport::new((0.0, 0.0, 1250.0, 120.0), 1024, 0.0);
        let lut = PaletteLut::new_with_ctb(ThemeMode::Light, None);
        let shx = crate::render::cached_shx_registry(None);
        let mut pix_ve = Pixmap::new(vp.width, vp.height).expect("pix");
        pix_ve.fill(SkColor::WHITE);
        let mut cache = std::collections::HashMap::new();
        let mut emitter_ve = RasterEmitter::new(
            RenderResources { ir: &disjoint_ir, lut: &lut, shx_registry: &shx, font: None },
            &vp,
            pix_ve,
            &mut cache,
            false,
        );
        let (used, fallback) = render_ir_with_backend(&mut emitter_ve, RenderBackend::Vello);
        assert_eq!(used, "vello");
        assert_eq!(fallback, None);
        assert!(emitter_ve.canvas.drawn >= 40);

        // 2. Overlapping WIPEOUT over queued text MUST still flush to preserve occlusion order!
        let mut overlap_ir = base;
        overlap_ir.primitives.push(RichPrimitive::PositionedText(Box::new(
            PositionedTextData {
                text: "COVERED".into(),
                anchor_world: [20.0, 50.0],
                height_world: 20.0,
                width_factor: 0.85,
                rotation_rad: 0.0,
                align_x: 0.0,
                align_y: 0.0,
                underlined: false,
                primary_font: String::new(),
                big_font: String::new(),
                etype: "TEXT",
                handle: None,
                is_label: true,
                label_group: None,
                group_full_text: None,
                group_anchor_world: None,
                style: text_st,
                clip_id: None,
            },
        )));
        overlap_ir.primitives.push(RichPrimitive::WipeoutMask {
            polygon: vec![[0.0, 0.0], [300.0, 0.0], [300.0, 200.0], [0.0, 200.0]],
            style: fill_st,
            clip_id: None,
        });
        let vp_ov = Viewport::new((0.0, 0.0, 300.0, 200.0), 256, 0.0);
        let mut pix_ov_ve = Pixmap::new(vp_ov.width, vp_ov.height).expect("pix");
        pix_ov_ve.fill(SkColor::WHITE);
        let mut cache_ov = std::collections::HashMap::new();
        let mut em_ov = RasterEmitter::new(
            RenderResources { ir: &overlap_ir, lut: &lut, shx_registry: &shx, font: None },
            &vp_ov,
            pix_ov_ve,
            &mut cache_ov,
            false,
        );
        let (ov_used, ov_fb) = render_ir_with_backend(&mut em_ov, RenderBackend::Vello);
        assert_eq!(ov_used, "vello");
        assert_eq!(ov_fb, None);
        // Every pixel inside covered zone must remain pure white (not occluded by deferred text).
        assert!(
            em_ov.canvas.pixmap.pixels().iter().all(|p| p.red() > 240 && p.green() > 240 && p.blue() > 240),
            "overlapping WipeoutMask must flush queued text before masking"
        );
    }
}

#[cfg(all(test, not(feature = "vello-experimental")))]
mod default_build_tests {
    use super::*;
    use crate::render::{PaletteLut, RenderResources, ThemeMode, Viewport};
    use crate::rich_ir::build_rich_scene_ir;
    use acadrust::entities::Line;
    use acadrust::{CadDocument, EntityType, Vector3};
    use std::collections::HashMap;
    use std::path::Path;
    use tiny_skia::Pixmap;

    #[test]
    fn default_build_rejects_vello_and_routes_auto_to_tiny_skia() {
        assert_eq!("tiny-skia".parse::<RenderBackend>().unwrap(), RenderBackend::TinySkia);
        assert_eq!("auto".parse::<RenderBackend>().unwrap(), RenderBackend::TinySkia);
        let err = "vello".parse::<RenderBackend>().unwrap_err();
        assert!(err.contains("vello-experimental"), "unexpected error: {err}");

        let mut doc = CadDocument::new();
        let mut l = Line::new();
        l.start = Vector3::new(0.0, 50.0, 0.0);
        l.end = Vector3::new(100.0, 50.0, 0.0);
        doc.add_entity(EntityType::Line(l)).expect("add line");
        let ir = build_rich_scene_ir(&doc, Path::new("default_fallback.dxf"), "Model", false, None)
            .expect("build rich scene ir");
        let vp = Viewport::new((0.0, 0.0, 100.0, 100.0), 64, 0.0);
        let lut = PaletteLut::new_with_ctb(ThemeMode::Light, None);
        let shx = crate::render::cached_shx_registry(None);
        let pix = Pixmap::new(vp.width, vp.height).expect("pixmap");
        let mut cache = HashMap::new();
        let mut emitter = RasterEmitter::new(
            RenderResources { ir: &ir, lut: &lut, shx_registry: &shx, font: None },
            &vp,
            pix,
            &mut cache,
            false,
        );
        let (used, fb) = render_ir_with_backend_composited(&mut emitter, RenderBackend::Vello, false);
        assert_eq!(used, "tiny-skia");
        assert_eq!(fb, None);
        assert!(emitter.canvas.drawn >= 1);
    }
}
