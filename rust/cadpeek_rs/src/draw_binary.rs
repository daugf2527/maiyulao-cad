//! Compact little-endian `DrawBinaryV1` (`CDRW`) renderer for interactive WebUI Canvas workers.
//!
//! Uses Relative-to-Center (RTC) `f32` pixel coordinates (`origin = [width * 0.5, height * 0.5]`),
//! `16x16` spatial tile batching that never changes what covers what ([`order_grid`]), and descending
//! importance-tier file order so progressive workers paint the drawing skeleton on Frame #1 without
//! XML/regex parsing. The page draws by `order_seq`, not by the order of the file.

mod order_grid;

use std::collections::HashMap;

use crate::render::{
    clamp_wide_stroke_mul, clip_polygon_f64, clip_segment_f64, for_each_clipped_run,
    resolve_linetype_dash_vector, ClipChainCuller, LinetypeScaleCtx, PixelProjector, TextPlacement,
    ThemeMode, Viewport,
};
use crate::rich_ir::{RichFillRule, RichPrimitive, StyleEntry};
use crate::svg_labels::{prepare_rich_ir_for_svg_opts, PreparedWebRichIr, SvgExportMemOpts};
use crate::CadError;
use order_grid::OrderGrid;

const MAGIC: &[u8; 4] = b"CDRW";
const VERSION: u32 = 1;
const TILE_GRID: usize = 16;
const MAX_BATCH_FLOATS: usize = 4096;
const BASE_STROKE_W: f32 = 0.95;
const THIN_LINE: f32 = 2.0;

const SUB_OPEN: u32 = 0 << 30;
const SUB_CLOSED: u32 = 1 << 30;
const SUB_CIRCLE: u32 = 2 << 30;

const SF_HAS_STROKE: u32 = 1 << 0;
const SF_HAS_FILL: u32 = 1 << 1;
const SF_EVENODD: u32 = 1 << 2;
const SF_IS_WEIGHT: u32 = 1 << 3;
const SF_NON_SCALING: u32 = 1 << 4;
const SF_BUTT_CAP: u32 = 1 << 5;

/// Metadata header returned alongside an encoded `DrawBinaryV1` payload.
#[derive(Debug, Clone)]
pub struct DrawBinaryOutcome {
    pub layout: String,
    pub width: u32,
    pub height: u32,
    pub bbox: [f64; 4],
    pub elements_written: usize,
    pub text_elements: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct StyleKey {
    stroke_rgba: u32,
    fill_rgba: u32,
    stroke_w_bits: u32,
    flags: u32,
    dash_start: u32,
    dash_len: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BatchKey {
    tile: u16,
    layer_idx: u16,
    style_idx: u16,
    clip_idx: i32,
}

struct ClipRec {
    parent_idx: i32,
    rule: u32,
    rings: Vec<Vec<f32>>,
}

struct BatchBuf {
    order_seq: u32,
    layer_idx: u16,
    style_idx: u16,
    clip_idx: i32,
    bbox: [f32; 4],
    subpaths: Vec<u32>,
    coords: Vec<f32>,
}

struct TextRec {
    order_seq: u32,
    layer_idx: u16,
    flags: u16,
    clip_idx: i32,
    rgba: u32,
    x: f32,
    y: f32,
    font_size: f32,
    text_len: f32,
    rot_deg: f32,
    rot_cx: f32,
    rot_cy: f32,
    bbox: [f32; 4],
}

struct PolyEmit<'a> {
    layer_idx: u16,
    style_idx: u16,
    clip_idx: i32,
    pts: &'a [[f64; 2]],
    closed: bool,
}

struct FillEmit<'a> {
    layer_idx: u16,
    contours: &'a [Vec<[f64; 2]>],
    rgb: (u8, u8, u8),
    alpha: u8,
    evenodd: bool,
    clip_idx: i32,
}

struct StrokeStyleSpec<'a> {
    rgb: (u8, u8, u8),
    alpha: u8,
    lw_mul: f32,
    dash: Option<&'a [f32]>,
    is_wide: bool,
}

struct CircleEmit<'a> {
    layer_idx: u16,
    style: &'a StyleEntry,
    center: [f64; 2],
    radius: f64,
    width_mul: f32,
    force_solid: bool,
    clip_id: Option<u32>,
}

struct TextEmit<'a> {
    layer_idx: u16,
    etype: &'a str,
    placement: &'a TextPlacement<'a>,
    rgb: (u8, u8, u8),
    clip_id: Option<u32>,
}

#[inline]
fn pack_rgba(rgb: (u8, u8, u8), alpha: u8) -> u32 {
    u32::from(rgb.0) | (u32::from(rgb.1) << 8) | (u32::from(rgb.2) << 16) | (u32::from(alpha) << 24)
}

#[inline]
fn union_bb(a: &mut [f32; 4], x: f32, y: f32) {
    if x < a[0] { a[0] = x; }
    if y < a[1] { a[1] = y; }
    if x > a[2] { a[2] = x; }
    if y > a[3] { a[3] = y; }
}

fn batch_tier(bbox: [f32; 4]) -> u8 {
    let diag = (bbox[2] - bbox[0]).max(0.0).hypot((bbox[3] - bbox[1]).max(0.0));
    if diag >= 32.0 { 0 } else if diag >= 4.0 { 1 } else { 2 }
}

fn text_bbox_rtc(x: f32, y: f32, fs: f32, width: f32, rot_deg: f32, cx: f32, cy: f32) -> [f32; 4] {
    let pad = (fs * 0.5).max(2.0);
    let local = [x - width - pad, y - fs * 1.3 - pad, x + width + pad, y + fs * 0.5 + pad];
    if rot_deg.abs() <= 0.5 { return local; }
    let (sin, cos) = rot_deg.to_radians().sin_cos();
    let mut bb = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for [px, py] in [[local[0], local[1]], [local[2], local[1]], [local[2], local[3]], [local[0], local[3]]] {
        let (dx, dy) = (px - cx, py - cy);
        union_bb(&mut bb, cx + dx * cos - dy * sin, cy + dx * sin + dy * cos);
    }
    bb
}

struct DrawEncoder<'a> {
    prep: &'a PreparedWebRichIr,
    rtc_x: f64,
    rtc_y: f64,
    subpixel_cull: bool,
    mega_guard: bool,
    layer_strings: Vec<u8>,
    text_strings: Vec<u8>,
    layer_map: HashMap<String, u16>,
    layer_ends: Vec<u32>,
    text_ends: Vec<u32>,
    dash_floats: Vec<f32>,
    dash_map: HashMap<Vec<u32>, (u32, u32)>,
    clips: Vec<ClipRec>,
    clip_map: Vec<i32>,
    hatch_clip_cache: HashMap<(Option<u32>, usize), i32>,
    styles: Vec<StyleKey>,
    style_map: HashMap<StyleKey, u16>,
    open_batches: HashMap<BatchKey, usize>,
    batches: Vec<BatchBuf>,
    texts: Vec<TextRec>,
    /// The last given `order_seq`. Every batch and text has its own.
    last_seq: u32,
    order: OrderGrid,
    elements_written: usize,
    text_elements: usize,
    /// Same pixel-space culler and sliver rule as SVG `<text>` and `--labels-json` (#1426).
    text_clip: ClipChainCuller<'a, &'a Viewport>,
}

impl<'a> DrawEncoder<'a> {
    fn new(prep: &'a PreparedWebRichIr) -> Self {
        let rtc_x = (prep.vp.width as f64) * 0.5;
        let rtc_y = (prep.vp.height as f64) * 0.5;
        let mut enc = Self {
            prep,
            rtc_x,
            rtc_y,
            subpixel_cull: prep.visible_entities > 60_000,
            mega_guard: prep.visible_entities > 250_000,
            layer_strings: Vec::new(),
            text_strings: Vec::new(),
            layer_map: HashMap::new(),
            layer_ends: Vec::new(),
            text_ends: Vec::new(),
            dash_floats: Vec::new(),
            dash_map: HashMap::new(),
            clips: Vec::new(),
            clip_map: Vec::new(),
            hatch_clip_cache: HashMap::new(),
            styles: Vec::new(),
            style_map: HashMap::new(),
            open_batches: HashMap::new(),
            batches: Vec::new(),
            texts: Vec::new(),
            last_seq: 0,
            order: OrderGrid::new(prep.vp.width, prep.vp.height),
            elements_written: 0,
            text_elements: 0,
            text_clip: ClipChainCuller::new(&prep.vp, &prep.ir.clips),
        };
        enc.init_ir_clips();
        enc
    }

    fn next_seq(&mut self) -> u32 {
        self.last_seq = self.last_seq.saturating_add(1);
        self.last_seq
    }

    #[inline]
    fn to_rtc(&self, px: f64, py: f64) -> (f32, f32) {
        ((px - self.rtc_x) as f32, (py - self.rtc_y) as f32)
    }

    fn init_ir_clips(&mut self) {
        let clip_rect = self.prep.vp.clip_rect();
        let (wf, hf) = (self.prep.vp.width as f64, self.prep.vp.height as f64);
        self.clip_map.reserve(self.prep.ir.clips.len());
        for reg in &self.prep.ir.clips {
            if reg.polygon_world.len() < 3 {
                self.clip_map.push(-1);
                continue;
            }
            let raw: Vec<(f64, f64)> = reg
                .polygon_world
                .iter()
                .map(|pt| self.prep.vp.to_px_f64(pt[0], pt[1]))
                .filter(|&(x, y)| x.is_finite() && y.is_finite())
                .collect();
            let clipped = clip_polygon_f64(&raw, clip_rect);
            if clipped.len() < 3 {
                self.clip_map.push(-1);
                continue;
            }
            let parent_idx = reg
                .parent_clip
                .and_then(|pid| self.clip_map.get(pid as usize).copied())
                .unwrap_or(-1);
            let mut rings = Vec::new();
            if reg.inverted {
                let mut outer = Vec::with_capacity(8);
                for (ox, oy) in [(0.0, 0.0), (wf, 0.0), (wf, hf), (0.0, hf)] {
                    let (rx, ry) = self.to_rtc(ox, oy);
                    outer.extend_from_slice(&[rx, ry]);
                }
                rings.push(outer);
            }
            let mut hole = Vec::with_capacity(clipped.len() * 2);
            for &(px, py) in clipped.as_ref() {
                let (rx, ry) = self.to_rtc(px, py);
                hole.extend_from_slice(&[rx, ry]);
            }
            rings.push(hole);
            let idx = self.clips.len() as i32;
            self.clips.push(ClipRec {
                parent_idx,
                rule: u32::from(reg.inverted),
                rings,
            });
            self.clip_map.push(idx);
        }
    }

    fn intern_layer(&mut self, name: &str) -> u16 {
        let key = if name.is_empty() { "0" } else { name };
        if let Some(&id) = self.layer_map.get(key) {
            return id;
        }
        let id = u16::try_from(self.layer_ends.len()).unwrap_or(u16::MAX);
        self.layer_strings.extend_from_slice(key.as_bytes());
        self.layer_ends.push(self.layer_strings.len() as u32);
        self.layer_map.insert(key.to_owned(), id);
        id
    }

    fn intern_dash(&mut self, dash: Option<&[f32]>) -> (u32, u32) {
        let Some(arr) = dash.filter(|d| d.len() >= 2) else {
            return (0, 0);
        };
        let key: Vec<u32> = arr.iter().map(|v| (v * 10.0).round() as u32).collect();
        if let Some(&span) = self.dash_map.get(&key) {
            return span;
        }
        let start = self.dash_floats.len() as u32;
        for &v in arr {
            self.dash_floats.push(((v * 10.0).round() / 10.0).max(0.0));
        }
        let span = (start, arr.len() as u32);
        self.dash_map.insert(key, span);
        span
    }

    fn intern_style(&mut self, key: StyleKey) -> u16 {
        if let Some(&id) = self.style_map.get(&key) {
            return id;
        }
        let id = u16::try_from(self.styles.len()).unwrap_or(u16::MAX);
        self.styles.push(key);
        self.style_map.insert(key, id);
        id
    }

    fn tile_of(&self, bb: [f32; 4]) -> u16 {
        let wf = (self.prep.vp.width.max(1)) as f32;
        let hf = (self.prep.vp.height.max(1)) as f32;
        let cx = 0.5 * (bb[0] + bb[2]) + (self.rtc_x as f32);
        let cy = 0.5 * (bb[1] + bb[3]) + (self.rtc_y as f32);
        let tx = ((cx / wf) * (TILE_GRID as f32)).floor().clamp(0.0, (TILE_GRID - 1) as f32) as u16;
        let ty = ((cy / hf) * (TILE_GRID as f32)).floor().clamp(0.0, (TILE_GRID - 1) as f32) as u16;
        ty * (TILE_GRID as u16) + tx
    }

    fn push_subpath(
        &mut self,
        layer_idx: u16,
        style_idx: u16,
        clip_idx: i32,
        tag: u32,
        coords: &[f32],
    ) {
        if coords.is_empty() { return; }
        let mut bb = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        // The whole width on each side: line weights keep their size on screen, so they are wider on the sheet when the
        // page shows it smaller.
        let (rgba, pad) = self
            .styles
            .get(usize::from(style_idx))
            .map_or((0, 0.0), |st| (st.stroke_rgba, f32::from_bits(st.stroke_w_bits)));
        if (tag & (3 << 30)) == SUB_CIRCLE && coords.len() == 3 {
            let (cx, cy, r) = (coords[0], coords[1], coords[2].abs());
            union_bb(&mut bb, cx - r, cy - r);
            union_bb(&mut bb, cx + r, cy + r);
            self.order.touch_box(bb, pad);
        } else {
            for pair in coords.chunks_exact(2) {
                union_bb(&mut bb, pair[0], pair[1]);
            }
            self.order.touch_path(coords, (tag & (3 << 30)) == SUB_CLOSED, pad);
        }
        let below = self.order.last_other(rgba);
        let tile = self.tile_of(bb);
        let bkey = BatchKey { tile, layer_idx, style_idx, clip_idx };
        let bidx = match self.open_batches.get(&bkey).copied() {
            Some(i) if self.batches[i].order_seq > below && self.batches[i].coords.len() + coords.len() <= MAX_BATCH_FLOATS => i,
            _ => {
                let i = self.batches.len();
                let order_seq = self.next_seq();
                self.batches.push(BatchBuf {
                    order_seq,
                    layer_idx,
                    style_idx,
                    clip_idx,
                    bbox: bb,
                    subpaths: Vec::new(),
                    coords: Vec::new(),
                });
                self.open_batches.insert(bkey, i);
                i
            }
        };
        self.order.mark(self.batches[bidx].order_seq, rgba);
        let b = &mut self.batches[bidx];
        for (k, v) in bb.into_iter().enumerate() {
            if k < 2 { b.bbox[k] = b.bbox[k].min(v); } else { b.bbox[k] = b.bbox[k].max(v); }
        }
        b.subpaths.push(tag);
        b.coords.extend_from_slice(coords);
    }

    fn resolve_dash(&self, style: &StyleEntry, force_solid: bool, explicit_dash: Option<[f32; 2]>) -> Option<Vec<f32>> {
        if let Some([a, b]) = explicit_dash { return Some(vec![a, b]); }
        if force_solid { return None; }
        resolve_linetype_dash_vector(&LinetypeScaleCtx {
            linetypes: &self.prep.ir.linetypes,
            lt_lower: style.linetype_name.as_str(),
            world_lt_scale: style.world_lt_scale(),
            pt_per_world_unit: self.prep.vp.scale,
            stroke_width_pt: 1.0,
            path_len_pt: 0.0,
            paper_space_linetype_scaling: self.prep.ir.paper_space_linetype_scaling,
            measurement_metric: self.prep.ir.measurement_metric,
            fallback_scale: 1.0,
        })
    }

    fn stroke_style_id(&mut self, spec: &StrokeStyleSpec<'_>) -> u16 {
        let sw = (BASE_STROKE_W * spec.lw_mul).max(0.45);
        let (ds, dl) = self.intern_dash(spec.dash);
        let mut flags = SF_HAS_STROKE;
        if !spec.is_wide { flags |= SF_IS_WEIGHT; }
        if !spec.is_wide || sw <= THIN_LINE { flags |= SF_NON_SCALING; }
        if spec.is_wide { flags |= SF_BUTT_CAP; }
        self.intern_style(StyleKey {
            stroke_rgba: pack_rgba(spec.rgb, spec.alpha),
            fill_rgba: 0,
            stroke_w_bits: sw.to_bits(),
            flags,
            dash_start: ds,
            dash_len: dl,
        })
    }

    fn clip_idx_of(&self, clip_id: Option<u32>) -> i32 {
        clip_id.and_then(|id| self.clip_map.get(id as usize).copied()).unwrap_or(-1)
    }

    fn emit_polyline_pts(&mut self, e: PolyEmit<'_>) {
        if e.pts.len() < 2 { return; }
        let clip_rect = self.prep.vp.clip_rect();
        let (wf, hf) = (self.prep.vp.width as f64, self.prep.vp.height as f64);
        let raw_pts: Vec<(f64, f64)> = e.pts
            .iter()
            .map(|p| self.prep.vp.to_px_f64(p[0], p[1]))
            .filter(|&(x, y)| x.is_finite() && y.is_finite())
            .collect();
        let dedup_dist = if self.mega_guard { 0.25 } else { 0.05 };
        let cull_tiny = self.mega_guard || self.subpixel_cull;
        let mut buf: Vec<f32> = Vec::new();
        let mut any = false;
        for_each_clipped_run(&raw_pts, e.closed, clip_rect, |run, keep_closed| {
            let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
            let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
            let (mut lx, mut ly, mut has_last) = (0.0_f64, 0.0_f64, false);
            buf.clear();
            let mut npts = 0u32;
            for &(px, py) in run {
                min_x = min_x.min(px); min_y = min_y.min(py);
                max_x = max_x.max(px); max_y = max_y.max(py);
                if has_last && (px - lx).hypot(py - ly) < dedup_dist { continue; }
                let (rx, ry) = self.to_rtc(px, py);
                buf.push(rx); buf.push(ry);
                lx = px; ly = py; has_last = true; npts += 1;
            }
            if npts < 2 || (cull_tiny && max_x - min_x < 0.25 && max_y - min_y < 0.25) { return; }
            if max_x < -32.0 || min_x > wf + 32.0 || max_y < -32.0 || min_y > hf + 32.0 { return; }
            let tag = (if keep_closed { SUB_CLOSED } else { SUB_OPEN }) | npts;
            self.push_subpath(e.layer_idx, e.style_idx, e.clip_idx, tag, &buf);
            any = true;
        });
        if any { self.elements_written += 1; }
    }

    fn push_hatch_clip(
        &mut self,
        parent_clip: Option<u32>,
        loops: &[Vec<[f64; 2]>],
        rule: RichFillRule,
    ) -> i32 {
        let key = (parent_clip, loops.as_ptr() as usize);
        if let Some(&cid) = self.hatch_clip_cache.get(&key) { return cid; }
        let clip_rect = self.prep.vp.clip_rect();
        let mut rings = Vec::new();
        for ring in loops {
            if ring.len() < 3 { continue; }
            let raw: Vec<(f64, f64)> = ring.iter().take(65536).map(|p| self.prep.vp.to_px_f64(p[0], p[1])).collect();
            let clipped = clip_polygon_f64(&raw, clip_rect);
            if clipped.len() < 3 { continue; }
            let mut flat = Vec::with_capacity(clipped.len() * 2);
            for &(px, py) in clipped.as_ref() {
                let (rx, ry) = self.to_rtc(px, py);
                flat.push(rx); flat.push(ry);
            }
            rings.push(flat);
        }
        if rings.is_empty() { return self.clip_idx_of(parent_clip); }
        let idx = self.clips.len() as i32;
        self.clips.push(ClipRec {
            parent_idx: self.clip_idx_of(parent_clip),
            rule: u32::from(rule == RichFillRule::EvenOdd),
            rings,
        });
        self.hatch_clip_cache.insert(key, idx);
        idx
    }

    fn emit_segments(
        &mut self,
        layer_idx: u16,
        style_idx: u16,
        clip_idx: i32,
        segments: &[([f64; 2], [f64; 2])],
    ) {
        let clip_rect = self.prep.vp.clip_rect();
        let min_len = if self.mega_guard { 0.25 } else { 0.05 };
        let mut any = false;
        for &(a, b) in segments {
            let p0 = self.prep.vp.to_px_f64(a[0], a[1]);
            let p1 = self.prep.vp.to_px_f64(b[0], b[1]);
            let Some(((s0x, s0y), (s1x, s1y))) = clip_segment_f64(p0, p1, clip_rect) else { continue; };
            if (s1x - s0x).hypot(s1y - s0y) < min_len { continue; }
            let (x0, y0) = self.to_rtc(s0x, s0y);
            let (x1, y1) = self.to_rtc(s1x, s1y);
            self.push_subpath(layer_idx, style_idx, clip_idx, SUB_OPEN | 2, &[x0, y0, x1, y1]);
            any = true;
        }
        if any { self.elements_written += 1; }
    }

    fn emit_filled(&mut self, e: FillEmit<'_>) {
        let clip_rect = self.prep.vp.clip_rect();
        let (wf, hf) = (self.prep.vp.width as f64, self.prep.vp.height as f64);
        let dedup = if self.mega_guard { 0.35 } else { 0.1 };
        let (mut gx0, mut gy0, mut gx1, mut gy1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        let mut rings: Vec<Vec<f32>> = Vec::new();
        for ring in e.contours {
            if ring.len() < 3 { continue; }
            let raw: Vec<(f64, f64)> = ring.iter().map(|p| self.prep.vp.to_px_f64(p[0], p[1])).filter(|&(x, y)| x.is_finite() && y.is_finite()).collect();
            let clipped = clip_polygon_f64(&raw, clip_rect);
            let mut flat = Vec::with_capacity(clipped.len() * 2);
            let (mut lx, mut ly, mut has) = (0.0_f64, 0.0_f64, false);
            for &(px, py) in clipped.as_ref() {
                gx0 = gx0.min(px); gy0 = gy0.min(py); gx1 = gx1.max(px); gy1 = gy1.max(py);
                if has && (px - lx).hypot(py - ly) < dedup { continue; }
                let (rx, ry) = self.to_rtc(px, py);
                flat.push(rx); flat.push(ry);
                lx = px; ly = py; has = true;
            }
            if flat.len() >= 6 { rings.push(flat); }
        }
        if rings.is_empty() || gx1 < -32.0 || gx0 > wf + 32.0 || gy1 < -32.0 || gy0 > hf + 32.0 { return; }
        let fill_rgba = pack_rgba(e.rgb, e.alpha);
        let flags = SF_HAS_FILL | if e.evenodd { SF_EVENODD } else { 0 };
        let style_idx = self.intern_style(StyleKey {
            stroke_rgba: 0, fill_rgba, stroke_w_bits: 0, flags, dash_start: 0, dash_len: 0,
        });
        let mut bb = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        let mut subpaths = Vec::with_capacity(rings.len());
        let mut coords = Vec::new();
        for r in rings {
            for p in r.chunks_exact(2) { union_bb(&mut bb, p[0], p[1]); }
            subpaths.push(SUB_CLOSED | ((r.len() / 2) as u32));
            coords.extend_from_slice(&r);
        }
        let order_seq = self.next_seq();
        self.order.touch_box(bb, 0.0);
        self.order.mark(order_seq, fill_rgba);
        self.batches.push(BatchBuf {
            order_seq, layer_idx: e.layer_idx, style_idx, clip_idx: e.clip_idx, bbox: bb, subpaths, coords,
        });
        self.elements_written += 1;
    }

    fn emit_text_prim(&mut self, e: TextEmit<'_>) {
        let p = e.placement;
        if p.text.is_empty() { return; }
        let px_h = p.height_world.abs() * self.prep.vp.scale * crate::rich_ir::text_layout::EM_PER_HEIGHT;
        if (e.etype == "LINETYPE" && px_h < 1.5) || (px_h < 0.35 && (self.mega_guard || self.subpixel_cull)) || px_h <= 0.0 || !px_h.is_finite() {
            return;
        }
        let (bx, by) = self.prep.vp.to_px_f64(p.anchor_world[0], p.anchor_world[1]);
        if !bx.is_finite() || !by.is_finite() { return; }
        let (wf, hf) = (self.prep.vp.width as f64, self.prep.vp.height as f64);
        let eff_rot = self.prep.vp.screen_text_rot_rad(p.rot_rad).to_degrees();
        let expanded: String = crate::render::expand_single_line_tabs(p.text, 512).into_iter().collect();
        if expanded.is_empty() { return; }
        let advance = crate::rich_ir::text_layout::line_advance_em(self.prep.font.as_deref(), &expanded)
            * px_h * f64::from(crate::rich_ir::text_layout::horizontal_scale(p.width_factor));
        let Some(page) = tiny_skia::Rect::from_xywh(0., 0., wf as f32, hf as f32) else { return; };
        let rot_f = if eff_rot.abs() > 0.5 { eff_rot as f32 } else { 0.0 };
        if !crate::rich_ir::text_layout::run_bounds(
            (bx as f32, by as f32), advance as f32, px_h as f32, (p.align_x, p.align_y), rot_f, 2.0 * px_h as f32,
        ).and_then(|r| r.intersect(&page)).is_some_and(|r| self.text_clip.keeps_run(r, e.clip_id)) { return; }
        let align_code = if p.align_x >= 0.75 { 2u16 } else if p.align_x >= 0.25 { 1u16 } else { 0u16 };
        let flags = align_code | if p.underlined { 4u16 } else { 0u16 };
        let (rx, ry_anchor) = self.to_rtc(bx, by);
        let ry = ry_anchor + (px_h * 0.85 * f64::from(p.align_y)) as f32;
        let text_len = if advance > 0.0 && advance.is_finite() { advance as f32 } else { 0.0 };
        let w_est = if text_len > 0.0 { text_len } else { (expanded.chars().count() as f32) * (px_h as f32) * 1.15 };
        let bb = text_bbox_rtc(rx, ry, px_h as f32, w_est, rot_f, rx, ry_anchor);
        self.text_strings.extend_from_slice(expanded.as_bytes());
        self.text_ends.push(self.text_strings.len() as u32);
        let rgba = pack_rgba(e.rgb, p.alpha);
        let order_seq = self.next_seq();
        self.order.touch_box(bb, 0.0);
        self.order.mark(order_seq, rgba);
        self.texts.push(TextRec {
            order_seq,
            layer_idx: e.layer_idx,
            flags,
            clip_idx: self.clip_idx_of(e.clip_id),
            rgba,
            x: rx, y: ry, font_size: px_h as f32, text_len, rot_deg: rot_f, rot_cx: rx, rot_cy: ry_anchor, bbox: bb,
        });
        self.elements_written += 1;
        self.text_elements += 1;
    }

    fn emit_circle(&mut self, e: CircleEmit<'_>) {
        let r = e.radius.abs();
        let r_px = r * self.prep.vp.scale;
        if r <= 0.0 || !r_px.is_finite() || ((self.subpixel_cull || self.mega_guard) && r_px < 0.25) { return; }
        let (cx, cy) = self.prep.vp.to_px_f64(e.center[0], e.center[1]);
        if !cx.is_finite() || !cy.is_finite() { return; }
        let (wf, hf) = (self.prep.vp.width as f64, self.prep.vp.height as f64);
        if cx + r_px < -32.0 || cx - r_px > wf + 32.0 || cy + r_px < -32.0 || cy - r_px > hf + 32.0 { return; }
        let rgb = self.prep.lut.resolve_resolved(e.style.color);
        let dash = self.resolve_dash(e.style, e.force_solid, None);
        let base_lw = self.prep.lut.effective_lw_mul(e.style);
        let st_idx = self.stroke_style_id(&StrokeStyleSpec {
            rgb, alpha: e.style.alpha, lw_mul: base_lw * e.width_mul, dash: dash.as_deref(), is_wide: false,
        });
        let clip_idx = self.clip_idx_of(e.clip_id);
        let (rx, ry) = self.to_rtc(cx, cy);
        if r_px < 50_000.0 && cx.abs() < 50_000.0 && cy.abs() < 50_000.0 {
            self.push_subpath(e.layer_idx, st_idx, clip_idx, SUB_CIRCLE | 1, &[rx, ry, r_px as f32]);
            self.elements_written += 1;
        } else {
            let steps = 128usize;
            let mut pts = Vec::with_capacity(steps);
            for i in 0..steps {
                let a = std::f64::consts::TAU * (i as f64) / (steps as f64);
                pts.push([e.center[0] + r * a.cos(), e.center[1] + r * a.sin()]);
            }
            self.emit_polyline_pts(PolyEmit { layer_idx: e.layer_idx, style_idx: st_idx, clip_idx, pts: &pts, closed: true });
        }
    }

    fn emit_all(&mut self) {
        let bg_rgb = if self.prep.lut.theme == ThemeMode::Dark { (0, 0, 0) } else { (255, 255, 255) };
        let prims = &self.prep.ir.primitives;
        for prim in prims {
            let Some(style) = self.prep.ir.styles.get(prim.style_id()) else { continue; };
            let layer_idx = self.intern_layer(style.layer_name.as_str());
            let base_lw = self.prep.lut.effective_lw_mul(style);
            match prim {
                RichPrimitive::StrokePolyline { pts, closed, width_mul, constant_width_world, force_solid, explicit_dash_px, clip_id, .. } => {
                    let is_wide = *constant_width_world > 1e-6;
                    let max_mul = ((self.prep.vp.width.max(self.prep.vp.height) as f32) / BASE_STROKE_W).max(6.0);
                    let eff_lw = if is_wide {
                        let cw_px = (*constant_width_world * self.prep.vp.scale) as f32;
                        clamp_wide_stroke_mul(cw_px / BASE_STROKE_W, base_lw * *width_mul, max_mul)
                    } else { base_lw * *width_mul };
                    let dash = self.resolve_dash(style, *force_solid, *explicit_dash_px);
                    let rgb = self.prep.lut.resolve_resolved(style.color);
                    let st = self.stroke_style_id(&StrokeStyleSpec {
                        rgb, alpha: style.alpha, lw_mul: eff_lw, dash: dash.as_deref(), is_wide,
                    });
                    self.emit_polyline_pts(PolyEmit { layer_idx, style_idx: st, clip_idx: self.clip_idx_of(*clip_id), pts, closed: *closed });
                }
                RichPrimitive::Circle { center, radius, width_mul, force_solid, clip_id, .. } => {
                    self.emit_circle(CircleEmit { layer_idx, style, center: *center, radius: *radius, width_mul: *width_mul, force_solid: *force_solid, clip_id: *clip_id });
                }
                RichPrimitive::StrokeSegments(seg_data) => {
                    let rgb = self.prep.lut.resolve_resolved(style.color);
                    let dash = self.resolve_dash(style, seg_data.force_solid, None);
                    let st = self.stroke_style_id(&StrokeStyleSpec {
                        rgb, alpha: style.alpha, lw_mul: base_lw * seg_data.width_mul, dash: dash.as_deref(), is_wide: false,
                    });
                    let cidx = match &seg_data.hatch_clip_loops {
                        Some((loops, rule)) => self.push_hatch_clip(seg_data.clip_id, loops, *rule),
                        None => self.clip_idx_of(seg_data.clip_id),
                    };
                    self.emit_segments(layer_idx, st, cidx, &seg_data.segments);
                }
                RichPrimitive::FilledContours { contours, fill_rule, use_fill_palette, alpha_override, gradient, clip_id, .. } => {
                    let rgb = if let Some(g) = gradient.as_deref() {
                        let c0 = self.prep.lut.resolve_fill_resolved(g.color0);
                        let c1 = self.prep.lut.resolve_fill_resolved(g.color1);
                        (
                            ((u16::from(c0.0) + u16::from(c1.0)) / 2) as u8,
                            ((u16::from(c0.1) + u16::from(c1.1)) / 2) as u8,
                            ((u16::from(c0.2) + u16::from(c1.2)) / 2) as u8,
                        )
                    } else if *use_fill_palette {
                        self.prep.lut.resolve_fill_resolved(style.color)
                    } else {
                        self.prep.lut.resolve_resolved(style.color)
                    };
                    self.emit_filled(FillEmit {
                        layer_idx, contours, rgb, alpha: alpha_override.unwrap_or(style.alpha),
                        evenodd: *fill_rule == RichFillRule::EvenOdd, clip_idx: self.clip_idx_of(*clip_id),
                    });
                }
                RichPrimitive::WipeoutMask { polygon, clip_id, .. } => {
                    self.emit_filled(FillEmit {
                        layer_idx, contours: std::slice::from_ref(polygon), rgb: bg_rgb,
                        alpha: 255, evenodd: true, clip_idx: self.clip_idx_of(*clip_id),
                    });
                }
                RichPrimitive::PointMarker { pos, clip_id, .. } => {
                    let d = 1.6 / self.prep.vp.scale.max(1e-9);
                    let rgb = self.prep.lut.resolve_resolved(style.color);
                    let st = self.stroke_style_id(&StrokeStyleSpec {
                        rgb, alpha: style.alpha, lw_mul: 0.75, dash: None, is_wide: false,
                    });
                    let cidx = self.clip_idx_of(*clip_id);
                    self.emit_polyline_pts(PolyEmit { layer_idx, style_idx: st, clip_idx: cidx, pts: &[[pos[0] - d, pos[1]], [pos[0] + d, pos[1]]], closed: false });
                    self.emit_polyline_pts(PolyEmit { layer_idx, style_idx: st, clip_idx: cidx, pts: &[[pos[0], pos[1] - d], [pos[0], pos[1] + d]], closed: false });
                }
                RichPrimitive::PositionedText(pt) => {
                    let rgb = self.prep.lut.resolve_resolved(style.color);
                    let pl = TextPlacement::from_rich(pt.as_ref(), style.alpha);
                    self.emit_text_prim(TextEmit { layer_idx, etype: pt.etype, placement: &pl, rgb, clip_id: pt.clip_id });
                }
                RichPrimitive::RasterQuad(_) => {}
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.batches.sort_by(|a, b| batch_tier(a.bbox).cmp(&batch_tier(b.bbox)).then_with(|| a.order_seq.cmp(&b.order_seq)));
        let layer_str_len = self.layer_strings.len() as u32;
        let total_str_len = layer_str_len + (self.text_strings.len() as u32);
        let mut out = Vec::with_capacity(64 + (total_str_len as usize) + self.batches.len() * 64 + self.texts.len() * 56);
        out.extend_from_slice(MAGIC);
        push_u32(&mut out, VERSION);
        push_u32(&mut out, self.prep.vp.width);
        push_u32(&mut out, self.prep.vp.height);
        push_u32(&mut out, self.elements_written as u32);
        push_u32(&mut out, 1);
        out.extend_from_slice(&self.rtc_x.to_le_bytes());
        out.extend_from_slice(&self.rtc_y.to_le_bytes());
        push_u32(&mut out, self.layer_ends.len() as u32);
        push_u32(&mut out, self.clips.len() as u32);
        push_u32(&mut out, self.styles.len() as u32);
        push_u32(&mut out, self.batches.len() as u32);
        push_u32(&mut out, self.texts.len() as u32);
        push_u32(&mut out, self.dash_floats.len() as u32);
        push_u32(&mut out, total_str_len);
        out.extend_from_slice(&self.layer_strings);
        out.extend_from_slice(&self.text_strings);
        while !out.len().is_multiple_of(4) { out.push(0); }
        for v in &self.layer_ends { push_u32(&mut out, *v); }
        for v in &self.text_ends { push_u32(&mut out, *v + layer_str_len); }
        for v in &self.dash_floats { push_f32(&mut out, *v); }
        for c in &self.clips {
            out.extend_from_slice(&c.parent_idx.to_le_bytes());
            push_u32(&mut out, c.rule);
            push_u32(&mut out, c.rings.len() as u32);
            for r in &c.rings {
                push_u32(&mut out, (r.len() / 2) as u32);
                for f in r { push_f32(&mut out, *f); }
            }
        }
        for s in &self.styles {
            push_u32(&mut out, s.stroke_rgba);
            push_u32(&mut out, s.fill_rgba);
            push_u32(&mut out, s.stroke_w_bits);
            push_u32(&mut out, s.flags);
            push_u32(&mut out, s.dash_start);
            push_u32(&mut out, s.dash_len);
        }
        for b in &self.batches {
            push_u32(&mut out, b.order_seq);
            out.extend_from_slice(&b.layer_idx.to_le_bytes());
            out.extend_from_slice(&b.style_idx.to_le_bytes());
            out.extend_from_slice(&b.clip_idx.to_le_bytes());
            for f in b.bbox { push_f32(&mut out, f); }
            push_u32(&mut out, b.subpaths.len() as u32);
            push_u32(&mut out, b.coords.len() as u32);
            for tag in &b.subpaths { push_u32(&mut out, *tag); }
            for f in &b.coords { push_f32(&mut out, *f); }
        }
        for t in &self.texts {
            push_u32(&mut out, t.order_seq);
            out.extend_from_slice(&t.layer_idx.to_le_bytes());
            out.extend_from_slice(&t.flags.to_le_bytes());
            out.extend_from_slice(&t.clip_idx.to_le_bytes());
            push_u32(&mut out, t.rgba);
            for f in [t.x, t.y, t.font_size, t.text_len, t.rot_deg, t.rot_cx, t.rot_cy] { push_f32(&mut out, f); }
            for f in t.bbox { push_f32(&mut out, f); }
        }
        out
    }
}

#[inline]
fn push_u32(out: &mut Vec<u8>, v: u32) { out.extend_from_slice(&v.to_le_bytes()); }
#[inline]
fn push_f32(out: &mut Vec<u8>, v: f32) { out.extend_from_slice(&v.to_le_bytes()); }

/// Encode a drawing layout into `DrawBinaryV1` (`CDRW`), matching the WebUI sanitizer contract
/// (rasters skipped without decoding, gradient fills blended to midpoint color), returning
/// `Ok(None)` only if the `u16` layer or style table overflows.
pub fn export_draw_binary_to_vec(
    opts: &SvgExportMemOpts<'_>,
) -> Result<Option<(DrawBinaryOutcome, Vec<u8>)>, CadError> {
    let prep = prepare_rich_ir_for_svg_opts(opts, false)?;
    let mut enc = DrawEncoder::new(&prep);
    enc.emit_all();
    if enc.layer_ends.len() > usize::from(u16::MAX) || enc.styles.len() > usize::from(u16::MAX) {
        return Ok(None);
    }
    let outcome = DrawBinaryOutcome {
        layout: prep.ir.active_layout.clone(),
        width: prep.vp.width,
        height: prep.vp.height,
        bbox: crate::round_bbox4_like_inspect([
            prep.scene_bbox.0,
            prep.scene_bbox.1,
            prep.scene_bbox.2,
            prep.scene_bbox.3,
        ]),
        elements_written: enc.elements_written,
        text_elements: enc.text_elements,
    };
    Ok(Some((outcome, enc.finish())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Line, Text};
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};

    #[test]
    fn draw_binary_encodes_lines_circle_and_cjk_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample_bin.dxf");
        let mut doc = CadDocument::new();
        let mut l = Line::default();
        l.start = Vector3::new(0.0, 0.0, 0.0);
        l.end = Vector3::new(200.0, 100.0, 0.0);
        doc.add_entity(EntityType::Line(l)).unwrap();
        let mut c = Circle::default();
        c.center = Vector3::new(100.0, 50.0, 0.0);
        c.radius = 25.0;
        doc.add_entity(EntityType::Circle(c)).unwrap();
        let mut t = Text::default();
        t.value = "测试文字".to_string();
        t.insertion_point = Vector3::new(40.0, 40.0, 0.0);
        t.height = 10.0;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
        let mut w = Line::default();
        w.common.layer = "WALL".to_string();
        w.start = Vector3::new(10.0, 10.0, 0.0);
        w.end = Vector3::new(180.0, 90.0, 0.0);
        doc.add_entity(EntityType::Line(w)).unwrap();
        DxfWriter::new(&doc).write_to_file(&path).unwrap();

        let (outcome, bytes) = export_draw_binary_to_vec(&SvgExportMemOpts {
            path: path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "dark",
            bbox_override: None,
            max_px: 1200,
            ctb_path: None,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap()
        .unwrap();

        assert_eq!(&bytes[0..4], b"CDRW");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 1);
        assert!(outcome.elements_written >= 3);
        assert_eq!(outcome.text_elements, 1);
        let batches = u32::from_le_bytes(bytes[52..56].try_into().unwrap());
        assert!(batches >= 1);
        let layer_cnt = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
        let text_cnt = u32::from_le_bytes(bytes[56..60].try_into().unwrap()) as usize;
        let str_len = u32::from_le_bytes(bytes[64..68].try_into().unwrap()) as usize;
        let str_pad = (4 - (str_len % 4)) % 4;
        let offs_start = 68 + str_len + str_pad;
        let last_layer_end = u32::from_le_bytes(bytes[offs_start + (layer_cnt - 1) * 4..offs_start + layer_cnt * 4].try_into().unwrap());
        let first_text_end = u32::from_le_bytes(bytes[offs_start + layer_cnt * 4..offs_start + (layer_cnt + 1) * 4].try_into().unwrap());
        assert!(layer_cnt >= 2);
        assert_eq!(text_cnt, 1);
        assert!(first_text_end > last_layer_end, "text_ends must follow contiguous layer_ends");
    }

    /// Point counts of the subpaths that are stroked and not filled.
    fn stroked_subpaths(bytes: &[u8]) -> Vec<u32> {
        let at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let [layers, clips, styles, batches, texts, dashes, strings] = [40, 44, 48, 52, 56, 60, 64].map(|i| at(i) as usize);
        assert_eq!(clips, 0);
        let styles_at = 68 + strings.next_multiple_of(4) + (layers + texts + dashes) * 4;
        let mut next = styles_at + styles * 24;
        let mut out = Vec::new();
        for _ in 0..batches {
            let style = u32::from(u16::from_le_bytes(bytes[next + 6..next + 8].try_into().unwrap()));
            let flags = at(styles_at + style as usize * 24 + 12);
            let (subpaths, coords) = (at(next + 28) as usize, at(next + 32) as usize);
            if flags & (SF_HAS_STROKE | SF_HAS_FILL) == SF_HAS_STROKE {
                out.extend((0..subpaths).map(|k| at(next + 36 + k * 4)));
            }
            next += 36 + (subpaths + coords) * 4;
        }
        assert_eq!(next, bytes.len());
        out
    }

    #[test]
    fn draw_binary_holds_the_thin_segment_of_a_partly_wide_polyline_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thin.dxf");
        let mut doc = CadDocument::new();
        let mut lp = acadrust::entities::LwPolyline::from_points(
            [(0., 0.), (100., 0.), (100., 100.)].map(|(x, y)| acadrust::Vector2::new(x, y)).to_vec(),
        );
        (lp.vertices[1].start_width, lp.vertices[1].end_width) = (5., 5.);
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let (_, bytes) = export_draw_binary_to_vec(&SvgExportMemOpts {
            path: path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "color",
            bbox_override: None,
            max_px: 1200,
            ctb_path: None,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap()
        .unwrap();
        // One open path of two points.
        assert_eq!(stroked_subpaths(&bytes), [SUB_OPEN | 2]);
    }
}
