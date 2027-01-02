//! Rotation-, mirror-, and scale-invariant geometric template matching ("以例找同")
//! over the unified `RichSceneIR` primitive stream.
//!
//! Solves exploded-block BOM takeoff: when CAD drawings have been `EXPLODE`d into loose
//! lines/arcs/circles (valves, parking stalls, sprinklers, luminaires, sockets, trees),
//! pass a single example `--like-bbox xmin,ymin,xmax,ymax` and locate every matching instance
//! across the entire drawing with exact center, bbox, rotation, scale, mirror flag, and score.

use crate::doc_loader::load_cached_doc;
use crate::error_classify::CadError;
use crate::rich_ir::{
    build_rich_scene_ir_prepared, PreparedLayout, RichBuildOptions, RichPrimitive, RichSceneIR,
};
use crate::scene_ir::NormalizedScene;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{hash_map::Entry, BTreeSet, HashMap, HashSet};
use std::f64::consts::TAU;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;

const MAX_TEMPLATE_SEGMENTS: usize = 512;
const MAX_TEMPLATE_CIRCLES: usize = 128;
const MAX_TEMPLATE_SAMPLES: usize = 180;
const MAX_CANDIDATE_HYPOTHESES: usize = 4_000;
const DEFAULT_MATCH_WORK_BUDGET: usize = 250_000;
const MAX_RETURNED_MATCHES: usize = 2_000;
/// Hypothesis dedup cell, as a fraction of the scaled template diagonal: proposals whose
/// template centers land in one cell (same rotation/scale bin) are one hypothesis.
const HYPOTHESIS_CELL_FRAC: f64 = 0.15;
/// Floor on the hypothesis dedup cell so a degenerate template diagonal cannot make it vanish.
const MIN_HYPOTHESIS_CELL: f64 = 1e-3;
/// Forward-recall tolerance, as a fraction of the scaled template diagonal: a mapped template
/// sample within this distance of drawing geometry counts as a hit. Shared by hypothesis
/// scoring and the per-cell located-fit comparison so the two can never disagree.
const FWD_RECALL_TOL_FRAC: f64 = 0.055;

/// How a hypothesis was proposed, weakest first. In one dedup cell a stronger proposal displaces
/// a weaker one, so a lone circle's zero-angle guess cannot shadow an evidenced fit nearby.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Proposal {
    /// Rotation-invariant guess from one circle with no orientation partner.
    Fallback,
    /// Transform pinned by a segment or circle pair (or the identity at the sample).
    Located,
    /// Every template ring found around one center.
    CompleteRing,
}

/// Lock-free geometric evaluation budget shared across sequential or parallel `rayon` template
/// matching calls, replacing ad-hoc per-density magic thresholds.
#[derive(Debug)]
pub(crate) struct MatchWorkBudget {
    remaining: AtomicUsize,
    exhausted: AtomicBool,
}

impl Default for MatchWorkBudget {
    fn default() -> Self {
        Self::new(DEFAULT_MATCH_WORK_BUDGET)
    }
}

impl MatchWorkBudget {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            remaining: AtomicUsize::new(limit),
            exhausted: AtomicBool::new(false),
        }
    }

    #[inline]
    pub(crate) fn is_exhausted(&self) -> bool {
        self.exhausted.load(Ordering::Relaxed)
    }

    #[inline]
    fn try_consume(&self, units: usize) -> bool {
        if self.exhausted.load(Ordering::Relaxed) {
            return false;
        }
        let mut cur = self.remaining.load(Ordering::Relaxed);
        loop {
            if cur < units {
                self.remaining.store(0, Ordering::Relaxed);
                self.exhausted.store(true, Ordering::Relaxed);
                return false;
            }
            match self.remaining.compare_exchange_weak(
                cur,
                cur - units,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SymbolTemplateStats {
    pub sample_bbox: [f64; 4],
    pub width: f64,
    pub height: f64,
    pub segment_count: usize,
    pub circle_count: usize,
    pub sample_points: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SymbolMatchItem {
    pub index: usize,
    pub center: [f64; 2],
    pub bbox: [f64; 4],
    pub rotation_deg: f64,
    pub scale: f64,
    pub mirrored: bool,
    pub score: f64,
    pub forward_recall: f64,
    pub local_precision: f64,
    pub is_sample: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_legend: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_handles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_layers: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SymbolMatchOutcome {
    pub ok: bool,
    pub layout: String,
    pub template: SymbolTemplateStats,
    pub min_score: f64,
    pub allow_scale: bool,
    pub allow_mirror: bool,
    pub total_matches: usize,
    pub returned: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<&'static str>,
    pub matches: Vec<SymbolMatchItem>,
}

/// Query cursors are separate from the legacy match-symbol and Python output.
#[derive(Debug, Clone, Serialize)]
pub struct SymbolMatchPage {
    #[serde(flatten)]
    pub outcome: SymbolMatchOutcome,
    pub offset: usize,
    pub next_offset: Option<usize>,
}

impl SymbolMatchOutcome {
    /// Page only after suppression and deterministic ranking. A capped search
    /// can still be partial on its last page without a usable next cursor.
    fn into_page(mut self, offset: usize, limit: usize) -> SymbolMatchPage {
        debug_assert_eq!(self.matches.len(), self.total_matches);
        let offset = offset.min(self.total_matches);
        let cap = if limit == 0 {
            MAX_RETURNED_MATCHES
        } else {
            limit.min(MAX_RETURNED_MATCHES)
        };
        self.matches.drain(..offset);
        self.matches.truncate(cap);
        for (idx, item) in self.matches.iter_mut().enumerate() {
            item.index = offset + idx + 1;
        }
        self.returned = self.matches.len();
        let end = offset + self.returned;
        let next_offset = (end < self.total_matches).then_some(end);
        self.truncated |= next_offset.is_some();
        SymbolMatchPage {
            outcome: self,
            offset,
            next_offset,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Seg2 {
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub len: f64,
    pub mid: [f64; 2],
    pub entity_idx: Option<usize>,
    pub in_block: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Circ2 {
    pub c: [f64; 2],
    pub r: f64,
    pub entity_idx: Option<usize>,
    pub in_block: bool,
}

/// Pre-indexed vector primitive stream + R*-Trees shared across all symbol template
/// queries against a drawing (zero redundant scene extraction across N legend symbols).
pub(crate) struct SceneGeomIndex {
    pub active_layout: String,
    pub segs: Vec<Seg2>,
    pub circs: Vec<Circ2>,
    pub handles: Vec<String>,
    pub layers: Vec<String>,
    pub seg_tree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub circ_tree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    circles_by_center_grid: OnceLock<CenterGrid>,
}

/// Matching options for [`match_template_from_geoms`] and [`match_symbol_in_scene`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct MatchOptions<'a> {
    pub min_score: f64,
    pub allow_scale: bool,
    pub scale_band: (f64, f64),
    pub allow_mirror: bool,
    /// When `true`, enforce a symmetric local-precision floor (`>= min_score * 0.78`)
    /// so look-alike symbols with extra interior strokes cannot match via recall alone.
    pub strict_local_precision: bool,
    /// Optional legend/schedule table bounding boxes; matches whose center falls inside
    /// any box are tagged `in_legend = true`.
    pub legend_bboxes: &'a [[f64; 4]],
}

#[derive(Debug, Clone, Copy)]
struct Sim2D {
    scale: f64,
    cos_t: f64,
    sin_t: f64,
    mirror_y: bool,
    tx: f64,
    ty: f64,
    rot_rad: f64,
}

impl Sim2D {
    #[inline]
    fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        let y = if self.mirror_y { -p[1] } else { p[1] };
        let rx = self.scale * (self.cos_t * p[0] - self.sin_t * y);
        let ry = self.scale * (self.sin_t * p[0] + self.cos_t * y);
        [rx + self.tx, ry + self.ty]
    }

    /// Minimum center/endpoint separation accepted by `from_segment_pair`.
    const MIN_PAIR_LEN: f64 = 1e-9;

    /// Solve exact 2D similarity mapping segment `(p0 -> p1)` onto `(q0 -> q1)`.
    fn from_segment_pair(
        p0: [f64; 2],
        p1: [f64; 2],
        q0: [f64; 2],
        q1: [f64; 2],
        mirror_y: bool,
    ) -> Option<Self> {
        let p0m = [p0[0], if mirror_y { -p0[1] } else { p0[1] }];
        let p1m = [p1[0], if mirror_y { -p1[1] } else { p1[1] }];
        let vx = p1m[0] - p0m[0];
        let vy = p1m[1] - p0m[1];
        let wx = q1[0] - q0[0];
        let wy = q1[1] - q0[1];
        let lv = vx.hypot(vy);
        let lw = wx.hypot(wy);
        if lv < Self::MIN_PAIR_LEN || lw < Self::MIN_PAIR_LEN {
            return None;
        }
        let scale = lw / lv;
        // Exact algebraic complex division `(wx + i*wy) / (vx + i*vy)` normalized:
        // replaces 2x `atan2` + `cos` + `sin` with 4 muls + 1 div + optional `atan2`.
        let inv_prod = 1.0 / (lv * lw);
        let cos_t = ((vx * wx + vy * wy) * inv_prod).clamp(-1.0, 1.0);
        let sin_t = ((vx * wy - vy * wx) * inv_prod).clamp(-1.0, 1.0);
        let rot_rad = sin_t.atan2(cos_t);
        let tx = q0[0] - scale * (cos_t * p0m[0] - sin_t * p0m[1]);
        let ty = q0[1] - scale * (sin_t * p0m[0] + cos_t * p0m[1]);
        Some(Self {
            scale,
            cos_t,
            sin_t,
            mirror_y,
            tx,
            ty,
            rot_rad,
        })
    }
}

#[inline]
fn point_to_segment_dist_sq(p: [f64; 2], s: &Seg2) -> f64 {
    let dx = s.b[0] - s.a[0];
    let dy = s.b[1] - s.a[1];
    let len_sq = dx * dx + dy * dy;
    if len_sq <= crate::MATCH_MIN_LEN_SQ {
        let ex = p[0] - s.a[0];
        let ey = p[1] - s.a[1];
        return ex * ex + ey * ey;
    }
    let t = (((p[0] - s.a[0]) * dx + (p[1] - s.a[1]) * dy) / len_sq).clamp(0.0, 1.0);
    // At t=1, reconstructing b as a + (b - a) can lose the endpoint.
    let [proj_x, proj_y] = if t == 1.0 { s.b } else { [s.a[0] + t * dx, s.a[1] + t * dy] };
    let ex = p[0] - proj_x;
    let ey = p[1] - proj_y;
    ex * ex + ey * ey
}

#[inline]
fn point_near_circle(p: [f64; 2], c: &Circ2, tol: f64) -> bool {
    // Squared annulus rejection avoids `hypot`/`sqrt` for 99% of non-matching circles:
    // `|d - r| <= tol` iff `max(0, r - tol)^2 <= d^2 <= (r + tol)^2`.
    let dx = p[0] - c.c[0];
    let dy = p[1] - c.c[1];
    let d2 = dx * dx + dy * dy;
    let r_hi = c.r + tol;
    if d2 > r_hi * r_hi {
        return false;
    }
    let r_lo = (c.r - tol).max(0.0);
    d2 >= r_lo * r_lo
}

fn push_seg(
    out: &mut Vec<Seg2>,
    a: [f64; 2],
    b: [f64; 2],
    entity_idx: Option<usize>,
    in_block: bool,
) {
    if !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()) {
        return;
    }
    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
    if len > 1e-6 {
        out.push(Seg2 {
            a,
            b,
            len,
            mid: [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])],
            entity_idx,
            in_block,
        });
    }
}

impl SceneGeomIndex {
    fn build_trees(
        active_layout: String,
        segs: Vec<Seg2>,
        circs: Vec<Circ2>,
        handles: Vec<String>,
        layers: Vec<String>,
    ) -> Self {
        let seg_tree = RTree::bulk_load(
            segs.iter()
                .enumerate()
                .map(|(i, s)| {
                    GeomWithData::new(
                        Rectangle::from_corners(
                            [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])],
                            [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])],
                        ),
                        i,
                    )
                })
                .collect(),
        );
        let circ_tree = RTree::bulk_load(
            circs
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    GeomWithData::new(
                        Rectangle::from_corners(
                            [c.c[0] - c.r, c.c[1] - c.r],
                            [c.c[0] + c.r, c.c[1] + c.r],
                        ),
                        i,
                    )
                })
                .collect(),
        );
        Self {
            active_layout,
            segs,
            circs,
            handles,
            layers,
            seg_tree,
            circ_tree,
            circles_by_center_grid: OnceLock::new(),
        }
    }

    /// Build a reusable spatial geometry index directly from L2 [`NormalizedScene`]
    /// (preserving exact entity handle/layer provenance, XREF/XCLIP, WIPEOUT, and nonplot rules).
    pub(crate) fn from_scene(
        scene: &NormalizedScene,
        layer_filter: Option<&HashSet<String>>,
    ) -> Self {
        let mut segs = Vec::with_capacity(scene.entities.len().min(32_768) * 2);
        let mut circs = Vec::new();
        let mut handles: Vec<String> = Vec::with_capacity(scene.entities.len());
        let mut layers: Vec<String> = Vec::with_capacity(scene.entities.len());

        for e in &scene.entities {
            handles.push(e.handle_hex.clone());
            layers.push(e.layer.clone());
        }

        for (ei, e) in scene.entities.iter().enumerate() {
            if e.occluded_by_wipeout || e.nonplot_in_source {
                continue;
            }
            if let Some(lf) = layer_filter {
                if !lf.contains(&e.layer.to_ascii_lowercase()) {
                    continue;
                }
            }
            let in_block = !e.block_path.is_empty();
            match e.etype.as_str() {
                "TEXT" | "MTEXT" | "ATTRIB" | "ACAD_PROXY_TEXT" | "DIMENSION" | "HATCH"
                | "WIPEOUT" | "IMAGE" | "OLE2FRAME" | "POINT" | "LEADER" | "MULTILEADER" => {
                    continue;
                }
                "CIRCLE" => {
                    if let Some(pa) = e.projected_arc.as_deref() {
                        let ru = pa.u.0.hypot(pa.u.1);
                        let rv = pa.v.0.hypot(pa.v.1);
                        let r = 0.5 * (ru + rv);
                        if r.is_finite()
                            && r > 1e-6
                            && (ru - rv).abs() <= r * 0.05
                            && pa.center.0.is_finite()
                            && pa.center.1.is_finite()
                        {
                            circs.push(Circ2 {
                                c: [pa.center.0, pa.center.1],
                                r,
                                entity_idx: Some(ei),
                                in_block,
                            });
                            continue;
                        }
                    }
                    // Fallback for non-uniformly scaled CIRCLE (ellipse)
                    for w in e.points.windows(2) {
                        push_seg(&mut segs, w[0], w[1], Some(ei), in_block);
                    }
                    if e.closed && e.points.len() >= 3 {
                        if let (Some(&last), Some(&first)) = (e.points.last(), e.points.first()) {
                            push_seg(&mut segs, last, first, Some(ei), in_block);
                        }
                    }
                }
                "ARC" | "ELLIPSE" => {
                    if let Some(pa) = e.projected_arc.as_deref() {
                        let ru = pa.u.0.hypot(pa.u.1);
                        let rv = pa.v.0.hypot(pa.v.1);
                        let r = 0.5 * (ru + rv);
                        if pa.sweep.abs() >= TAU - 1e-3
                            && r.is_finite()
                            && r > 1e-6
                            && (ru - rv).abs() <= r * 0.05
                            && pa.center.0.is_finite()
                            && pa.center.1.is_finite()
                        {
                            circs.push(Circ2 {
                                c: [pa.center.0, pa.center.1],
                                r,
                                entity_idx: Some(ei),
                                in_block,
                            });
                            continue;
                        }
                    }
                    for w in e.points.windows(2) {
                        push_seg(&mut segs, w[0], w[1], Some(ei), in_block);
                    }
                    if e.closed && e.points.len() >= 3 {
                        if let (Some(&last), Some(&first)) = (e.points.last(), e.points.first()) {
                            push_seg(&mut segs, last, first, Some(ei), in_block);
                        }
                    }
                }
                "LINE" => {
                    if e.points.len() >= 2 {
                        push_seg(&mut segs, e.points[0], e.points[1], Some(ei), in_block);
                    }
                }
                "LWPOLYLINE" | "POLYLINE" | "POLYLINE2D" | "POLYLINE3D" | "SOLID" | "SPLINE" => {
                    for w in e.points.windows(2) {
                        push_seg(&mut segs, w[0], w[1], Some(ei), in_block);
                    }
                    if e.closed && e.points.len() >= 3 {
                        if let (Some(&last), Some(&first)) = (e.points.last(), e.points.first()) {
                            push_seg(&mut segs, last, first, Some(ei), in_block);
                        }
                    }
                }
                _ => {}
            }
        }

        Self::build_trees(scene.active_layout.clone(), segs, circs, handles, layers)
    }

    pub(crate) fn from_rich_ir(ir: &RichSceneIR, layer_filter: Option<&HashSet<String>>) -> Self {
        let (segs, circs) = extract_scene_geometry(ir, layer_filter);
        Self::build_trees(ir.active_layout.clone(), segs, circs, Vec::new(), Vec::new())
    }
}

fn extract_scene_geometry(
    ir: &RichSceneIR,
    layer_filter: Option<&HashSet<String>>,
) -> (Vec<Seg2>, Vec<Circ2>) {
    let mut segs = Vec::with_capacity(ir.primitives.len().min(32_768) * 2);
    let mut circs = Vec::new();
    for prim in &ir.primitives {
        if let Some(lf) = layer_filter {
            let lname = ir
                .styles
                .get(prim.style_id())
                .map(|s| s.layer_name.to_ascii_lowercase())
                .unwrap_or_default();
            if !lf.contains(&lname) {
                continue;
            }
        }
        match prim {
            RichPrimitive::StrokePolyline { pts, closed, .. } => {
                for w in pts.windows(2) {
                    push_seg(&mut segs, w[0], w[1], None, false);
                }
                if *closed && pts.len() >= 3 {
                    if let (Some(&last), Some(&first)) = (pts.last(), pts.first()) {
                        push_seg(&mut segs, last, first, None, false);
                    }
                }
            }
            RichPrimitive::StrokeSegments(seg_data) => {
                let crate::rich_ir::StrokeSegmentsData {
                    segments,
                    hatch_clip_loops,
                    ..
                } = seg_data.as_ref();
                // Skip dense hatch pattern interiors; keep structural wireframes
                if hatch_clip_loops.is_none() {
                    for &(a, b) in segments {
                        push_seg(&mut segs, a, b, None, false);
                    }
                }
            }
            RichPrimitive::Circle { center, radius, .. } => {
                let r = radius.abs();
                if r.is_finite() && r > 1e-6 && center[0].is_finite() && center[1].is_finite() {
                    circs.push(Circ2 {
                        c: *center,
                        r,
                        entity_idx: None,
                        in_block: false,
                    });
                }
            }
            RichPrimitive::FilledContours { contours, .. } => {
                for ring in contours {
                    if ring.len() >= 3 && ring.len() <= 64 {
                        for w in ring.windows(2) {
                            push_seg(&mut segs, w[0], w[1], None, false);
                        }
                        if let (Some(&last), Some(&first)) = (ring.last(), ring.first()) {
                            push_seg(&mut segs, last, first, None, false);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (segs, circs)
}

fn seg_inside_bbox(s: &Seg2, b: [f64; 4], pad: f64) -> bool {
    let x0 = b[0] - pad;
    let y0 = b[1] - pad;
    let x1 = b[2] + pad;
    let y1 = b[3] + pad;
    s.a[0] >= x0
        && s.a[0] <= x1
        && s.a[1] >= y0
        && s.a[1] <= y1
        && s.b[0] >= x0
        && s.b[0] <= x1
        && s.b[1] >= y0
        && s.b[1] <= y1
}

fn circ_inside_bbox(c: &Circ2, b: [f64; 4], pad: f64) -> bool {
    c.c[0] - c.r >= b[0] - pad
        && c.c[0] + c.r <= b[2] + pad
        && c.c[1] - c.r >= b[1] - pad
        && c.c[1] + c.r <= b[3] + pad
}

fn sample_geometry_points(segs: &[Seg2], circs: &[Circ2], max_pts: usize) -> Vec<[f64; 2]> {
    let total_len: f64 = segs.iter().map(|s| s.len).sum::<f64>()
        + circs.iter().map(|c| TAU * c.r).sum::<f64>();
    if total_len <= 1e-9 {
        return Vec::new();
    }
    let step = (total_len / (max_pts as f64)).max(1e-6);
    let mut pts = Vec::with_capacity(max_pts + 32);
    for s in segs {
        let n = ((s.len / step).ceil() as usize).clamp(2, 24);
        for i in 0..=n {
            let t = (i as f64) / (n as f64);
            pts.push([s.a[0] + (s.b[0] - s.a[0]) * t, s.a[1] + (s.b[1] - s.a[1]) * t]);
        }
    }
    for c in circs {
        let n = ((TAU * c.r / step).ceil() as usize).clamp(12, 32);
        for i in 0..n {
            let a = TAU * (i as f64) / (n as f64);
            pts.push([c.c[0] + c.r * a.cos(), c.c[1] + c.r * a.sin()]);
        }
    }
    if pts.len() > max_pts {
        let stride = (pts.len() as f64) / (max_pts as f64);
        let mut thinned = Vec::with_capacity(max_pts);
        for i in 0..max_pts {
            let idx = ((i as f64) * stride).floor() as usize;
            if let Some(&p) = pts.get(idx) {
                thinned.push(p);
            }
        }
        return thinned;
    }
    pts
}

pub(crate) fn compute_geom_bbox(segs: &[Seg2], circs: &[Circ2]) -> Option<[f64; 4]> {
    let (mut x0, mut y0, mut x1, mut y1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for s in segs {
        x0 = x0.min(s.a[0]).min(s.b[0]);
        y0 = y0.min(s.a[1]).min(s.b[1]);
        x1 = x1.max(s.a[0]).max(s.b[0]);
        y1 = y1.max(s.a[1]).max(s.b[1]);
    }
    for c in circs {
        x0 = x0.min(c.c[0] - c.r);
        y0 = y0.min(c.c[1] - c.r);
        x1 = x1.max(c.c[0] + c.r);
        y1 = y1.max(c.c[1] + c.r);
    }
    if x0 <= x1 && y0 <= y1 {
        Some([x0, y0, x1, y1])
    } else {
        None
    }
}

pub(crate) fn bbox_iou(a: [f64; 4], b: [f64; 4]) -> f64 {
    const SYMBOL_AREA_FLOOR: f64 = 1e-9;
    let (inter, union) = crate::bbox_overlap::intersection_union(a, b, SYMBOL_AREA_FLOOR);
    inter / union.max(SYMBOL_AREA_FLOOR)
}

fn normalize_deg(rad: f64) -> f64 {
    let mut deg = rad.to_degrees() % 360.0;
    if deg < 0.0 {
        deg += 360.0;
    }
    if (deg - 360.0).abs() < 1e-4 || deg.abs() < 1e-4 {
        0.0
    } else {
        (deg * 100.0).round() / 100.0
    }
}

/// Core geometric template matcher operating on an already-normalized [`RichSceneIR`].
pub fn match_symbol_in_ir(
    ir: &RichSceneIR,
    sample_bbox: [f64; 4],
    min_score: f64,
    allow_scale: bool,
    allow_mirror: bool,
    layers: &[String],
    limit: usize,
) -> Result<SymbolMatchOutcome, CadError> {
    let matches = ranked_matches(ir, sample_bbox, min_score, allow_scale, allow_mirror, layers)?;
    Ok(matches.into_page(0, limit).outcome)
}

fn ranked_matches(
    ir: &RichSceneIR,
    sample_bbox: [f64; 4],
    min_score: f64,
    allow_scale: bool,
    allow_mirror: bool,
    layers: &[String],
) -> Result<SymbolMatchOutcome, CadError> {
    let layer_filter: Option<HashSet<String>> = if layers.is_empty() {
        None
    } else {
        Some(layers.iter().map(|s| s.to_ascii_lowercase()).collect())
    };
    let index = SceneGeomIndex::from_rich_ir(ir, layer_filter.as_ref());
    match_bbox_in_index(
        &index,
        sample_bbox,
        MatchOptions {
            min_score,
            allow_scale,
            scale_band: (0.25, 4.0),
            allow_mirror,
            strict_local_precision: false,
            legend_bboxes: &[],
        },
    )
}

pub(crate) enum MatchRequest<'a> {
    Example(MatchOptions<'a>),
    Takeoff(MatchOptions<'a>),
}

// Explicit geometry callers still use sampled envelopes for cross-template suppression.
impl<'a> From<MatchOptions<'a>> for MatchRequest<'a> {
    fn from(opts: MatchOptions<'a>) -> Self {
        Self::Takeoff(opts)
    }
}

/// Match a template specified by `sample_bbox` directly against a pre-indexed [`SceneGeomIndex`].
pub(crate) fn match_bbox_in_index(
    index: &SceneGeomIndex,
    sample_bbox: [f64; 4],
    opts: MatchOptions<'_>,
) -> Result<SymbolMatchOutcome, CadError> {
    if !sample_bbox.iter().all(|v| v.is_finite()) {
        return Err(CadError::invalid_bbox("sample_bbox must contain finite coordinates"));
    }
    let sb = [
        sample_bbox[0].min(sample_bbox[2]),
        sample_bbox[1].min(sample_bbox[3]),
        sample_bbox[0].max(sample_bbox[2]),
        sample_bbox[1].max(sample_bbox[3]),
    ];
    let sb_w = sb[2] - sb[0];
    let sb_h = sb[3] - sb[1];
    if sb_w < 1e-6 && sb_h < 1e-6 {
        return Err(CadError::invalid_bbox("sample_bbox has zero area"));
    }
    let pad = sb_w.max(sb_h) * 0.02;
    let tpl_segs: Vec<Seg2> = index
        .segs
        .iter()
        .copied()
        .filter(|s| seg_inside_bbox(s, sb, pad))
        .collect();
    let tpl_circs: Vec<Circ2> = index
        .circs
        .iter()
        .copied()
        .filter(|c| circ_inside_bbox(c, sb, pad))
        .collect();
    let budget = MatchWorkBudget::default();
    let request = MatchRequest::Example(opts);
    match_template_from_geoms_with_budget(index, sb, tpl_segs, tpl_circs, request, &budget)
}

/// Lexicographic `(x, y)` order on points, used to break ties by geometry, not input order.
fn cmp_point(p: [f64; 2], q: [f64; 2]) -> std::cmp::Ordering {
    p[0].total_cmp(&q[0]).then_with(|| p[1].total_cmp(&q[1]))
}

/// Direction-free geometric order on segments: compare their lower endpoints, then the upper.
fn cmp_seg_geometry(a: &Seg2, b: &Seg2) -> std::cmp::Ordering {
    let ends = |s: &Seg2| {
        if cmp_point(s.a, s.b).is_le() { (s.a, s.b) } else { (s.b, s.a) }
    };
    let (a_lo, a_hi) = ends(a);
    let (b_lo, b_hi) = ends(b);
    cmp_point(a_lo, b_lo).then_with(|| cmp_point(a_hi, b_hi))
}

/// Geometric order on transforms, the last tie-break between equally good hypotheses.
fn cmp_sim(a: &Sim2D, b: &Sim2D) -> std::cmp::Ordering {
    cmp_point([a.tx, a.ty], [b.tx, b.ty])
        .then_with(|| a.rot_rad.total_cmp(&b.rot_rad))
        .then_with(|| a.scale.total_cmp(&b.scale))
        .then_with(|| a.mirror_y.cmp(&b.mirror_y))
}

fn center_key(center: [f64; 2]) -> [u64; 2] {
    // Signed zero denotes the same coordinate in geometric comparisons.
    center.map(|v| if v == 0.0 { 0 } else { v.to_bits() })
}

/// Scene circles bucketed by radius octave, then by a center grid whose cell is at
/// least the largest [`RING_CENTER_REL_TOL`] tolerance in that octave. A ring-group
/// lookup therefore probes 3x3 cells per octave (more only where the coordinate rounding
/// floor of [`circles_share_center`] outgrows a cell) instead of every circle whose bounds
/// overlap the center. Building it is one linear pass over the circles.
#[derive(Debug, Default)]
struct CenterGrid {
    cells: HashMap<(i32, i64, i64), Vec<usize>>,
    /// Octaves holding at least one circle. A probe only visits these, so a wide scale band
    /// over a drawing with few circle sizes is not charged for octaves that cannot match.
    levels: BTreeSet<i32>,
}

impl CenterGrid {
    fn level(r: f64) -> i32 {
        r.log2().floor() as i32
    }

    /// Radii in `level` are below `2^(level + 1)`, so no [`RING_CENTER_REL_TOL`] offset there
    /// exceeds this cell.
    fn size(level: i32) -> f64 {
        (RING_CENTER_REL_TOL * 2_f64.powi(level.saturating_add(1))).max(Sim2D::MIN_PAIR_LEN)
    }

    /// `as i64` saturates far from the origin, which only merges buckets.
    fn cell(level: i32, c: [f64; 2]) -> (i32, i64, i64) {
        let size = Self::size(level);
        (level, (c[0] / size).floor() as i64, (c[1] / size).floor() as i64)
    }

    fn build(circs: &[Circ2]) -> Self {
        let mut cells: HashMap<_, Vec<usize>> = HashMap::new();
        let mut levels = BTreeSet::new();
        for (i, c) in circs.iter().enumerate() {
            if c.r > 0.0 && c.r.is_finite() && c.c.iter().all(|v| v.is_finite()) {
                let level = Self::level(c.r);
                levels.insert(level);
                cells.entry(Self::cell(level, c.c)).or_default().push(i);
            }
        }
        Self { cells, levels }
    }
}

/// Complete concentric fits of `template` built from the drawing circles in one ring group with
/// `probe` (see [`circles_in_one_ring_group`], so drafting noise on a copy's center still counts),
/// outermost first. `None` means the budget ran out.
///
/// Cost per probe: one unit per cell scanned (3x3 unless the coordinate rounding floor outgrows
/// the cell) in each occupied octave of the scaled radius range,
/// one per circle in those cells, and one per template ring checked against a candidate.
///
/// Every fit is returned, not just the outermost: with a 10/5 template and 20/10/5 drawn on one
/// center both 20/10 and 10/5 are complete, and scoring decides which one the drawing shows.
fn ring_seeds(
    index: &SceneGeomIndex,
    probe: &Circ2,
    template: &[Circ2],
    scale_band: (f64, f64),
    budget: &MatchWorkBudget,
) -> Option<Vec<Sim2D>> {
    let Some(anchor) = template.first() else {
        return Some(Vec::new());
    };
    let smallest = template.iter().map(|c| c.r).fold(anchor.r, f64::min);
    let slack = 16.0 * f64::EPSILON;
    let r_lo = (scale_band.0 * smallest * (1.0 - slack)).max(f64::MIN_POSITIVE);
    let r_hi = scale_band.1 * anchor.r * (1.0 + slack);
    if !(r_lo <= r_hi && r_hi.is_finite() && probe.c.iter().all(|v| v.is_finite())) {
        return Some(Vec::new());
    }
    // Shared across every template matched against this scene.
    let grid = index
        .circles_by_center_grid
        .get_or_init(|| CenterGrid::build(&index.circs));
    let mut rings: Vec<Circ2> = Vec::new();
    let (level_lo, level_hi) = (CenterGrid::level(r_lo), CenterGrid::level(r_hi));
    // `circles_share_center` also accepts offsets up to the coordinate rounding floor, which far
    // from the origin can exceed a small-radius cell; widen the window to cover it there.
    let coord = probe.c[0].abs().max(probe.c[1].abs());
    let rounding_reach = 4.0 * f64::EPSILON * coord * (1.0 + 8.0 * f64::EPSILON);
    for &level in grid.levels.range(level_lo..=level_hi) {
        let size = CenterGrid::size(level);
        let reach = ((rounding_reach / size).ceil() as i64).max(1);
        let (_, gx, gy) = CenterGrid::cell(level, probe.c);
        for x in gx.saturating_sub(reach)..=gx.saturating_add(reach) {
            for y in gy.saturating_sub(reach)..=gy.saturating_add(reach) {
                if !budget.try_consume(1) {
                    return None;
                }
                let Some(ids) = grid.cells.get(&(level, x, y)) else {
                    continue;
                };
                for &i in ids {
                    if !budget.try_consume(1) {
                        return None;
                    }
                    let circle = index.circs[i];
                    if (r_lo..=r_hi).contains(&circle.r)
                        && circles_in_one_ring_group(probe, &circle)
                    {
                        rings.push(circle);
                    }
                }
            }
        }
    }
    // Saturated cells can repeat across probes; duplicates carry equal radii.
    rings.sort_by(|a, b| a.r.total_cmp(&b.r));
    rings.dedup_by(|b, a| a.r == b.r);
    let mut seeds = Vec::new();
    // The outermost drawing ring can be unrelated. Check all template radii
    // before giving a candidate priority, allowing only scaling roundoff.
    // Radius noise is deliberately not tolerated here: a copy whose ring radii carry drafting
    // noise gets no ring seed and falls back to the per-circle rotation-invariant proposal in
    // the caller, which still finds it, only without complete-ring priority in the grid.
    'outer: for outer in rings.iter().rev() {
        let scale = outer.r / anchor.r;
        if !(scale_band.0..=scale_band.1).contains(&scale) {
            continue;
        }
        for ring in &template[1..] {
            if !budget.try_consume(1) {
                return None;
            }
            let expected = scale * ring.r;
            let roundoff = 8.0 * f64::EPSILON * expected;
            let i = rings.partition_point(|c| c.r < expected - roundoff);
            if i == rings.len() || rings[i].r > expected + roundoff {
                continue 'outer;
            }
        }
        seeds.push(Sim2D {
            scale,
            cos_t: 1.0,
            sin_t: 0.0,
            mirror_y: false,
            tx: outer.c[0] - scale * anchor.c[0],
            ty: outer.c[1] - scale * anchor.c[1],
            rot_rad: 0.0,
        });
    }
    Some(seeds)
}

/// Center offset, as a fraction of the smaller radius, below which a drawing circle still
/// belongs to the ring group around a probe in [`ring_seeds`]. Only used to group the rings of a
/// copy of an exactly concentric (rotation-invariant) template, whose seeds are zero-angle
/// anyway, so it can never collapse an orientation: which template circle carries an angle is
/// decided by [`circles_share_center`] alone.
const RING_CENTER_REL_TOL: f64 = 1e-3;

/// Whether drawing circle `b` counts as one of the rings around `a` when seeding a concentric
/// template: coincident centers (see [`circles_share_center`]) or drafting noise up to
/// [`RING_CENTER_REL_TOL`] of the smaller radius, so a large ring cannot swallow a small
/// eccentric circle.
fn circles_in_one_ring_group(a: &Circ2, b: &Circ2) -> bool {
    let distance = (b.c[0] - a.c[0]).hypot(b.c[1] - a.c[1]);
    circles_share_center(a, b) || distance < RING_CENTER_REL_TOL * a.r.abs().min(b.r.abs())
}

/// Whether `a` and `b` coincide within the IEEE-754 coordinate-rounding floor (or
/// [`Sim2D::MIN_PAIR_LEN`]), so no valid non-degenerate orientation vector exists between them.
/// Avoids heuristic radius-fraction cutoffs that collapse small real offsets between large rings.
fn circles_share_center(a: &Circ2, b: &Circ2) -> bool {
    let distance = (b.c[0] - a.c[0]).hypot(b.c[1] - a.c[1]);
    // Only the subtracted center coordinates contribute rounding error to `distance`;
    // excluding radii ensures huge rings near the origin never hide small real offsets.
    let coord_scale = a.c[0]
        .abs()
        .max(a.c[1].abs())
        .max(b.c[0].abs())
        .max(b.c[1].abs());
    let rounding_floor = 4.0 * f64::EPSILON * coord_scale;
    let tol = if rounding_floor.is_finite() {
        rounding_floor.max(Sim2D::MIN_PAIR_LEN)
    } else {
        return true;
    };
    !distance.is_finite() || distance < tol
}

/// Core geometric template matcher operating on explicit template geometry `(tpl_segs, tpl_circs)`
/// against a pre-indexed [`SceneGeomIndex`] with an explicit shared lock-free [`MatchWorkBudget`].
pub(crate) fn match_template_from_geoms_with_budget<'a>(
    index: &SceneGeomIndex,
    sample_bbox: [f64; 4],
    mut tpl_segs: Vec<Seg2>,
    mut tpl_circs: Vec<Circ2>,
    request: impl Into<MatchRequest<'a>>,
    budget: &MatchWorkBudget,
) -> Result<SymbolMatchOutcome, CadError> {
    let (opts, report_geometry) = match request.into() {
        MatchRequest::Example(opts) => (opts, true),
        MatchRequest::Takeoff(opts) => (opts, false),
    };
    let sb = [
        sample_bbox[0].min(sample_bbox[2]),
        sample_bbox[1].min(sample_bbox[3]),
        sample_bbox[0].max(sample_bbox[2]),
        sample_bbox[1].max(sample_bbox[3]),
    ];
    let min_score = crate::error_classify::validate_min_score_typed(opts.min_score)?;
    let allow_scale = opts.allow_scale;
    let allow_mirror = opts.allow_mirror;

    if tpl_segs.is_empty() && tpl_circs.is_empty() {
        return Err(CadError::invalid_args(format!(
            "EmptyTemplate: no vector segments or circles found inside sample_bbox {:?}",
            sb
        )));
    }

    // Keep longest segments / largest circles if template is overly dense. Equal lengths
    // (a square seat's four sides) and equal radii fall back to a geometric order, so the
    // anchor primitive, the truncation and the sample points never follow entity order.
    tpl_segs.sort_by(|a, b| b.len.total_cmp(&a.len).then_with(|| cmp_seg_geometry(a, b)));
    tpl_segs.truncate(MAX_TEMPLATE_SEGMENTS);
    tpl_circs.sort_by(|a, b| b.r.total_cmp(&a.r).then_with(|| cmp_point(a.c, b.c)));
    tpl_circs.truncate(MAX_TEMPLATE_CIRCLES);

    let tpl_tight = compute_geom_bbox(&tpl_segs, &tpl_circs).unwrap_or(sb);
    let tpl_w = (tpl_tight[2] - tpl_tight[0]).max(1e-6);
    let tpl_h = (tpl_tight[3] - tpl_tight[1]).max(1e-6);
    let tpl_diag = tpl_w.hypot(tpl_h).max(1e-6);
    let tpl_center = [
        0.5 * (tpl_tight[0] + tpl_tight[2]),
        0.5 * (tpl_tight[1] + tpl_tight[3]),
    ];

    // Shift template geometry to local centroid frame for numerical precision
    let local_segs: Vec<Seg2> = tpl_segs
        .iter()
        .map(|s| Seg2 {
            a: [s.a[0] - tpl_center[0], s.a[1] - tpl_center[1]],
            b: [s.b[0] - tpl_center[0], s.b[1] - tpl_center[1]],
            len: s.len,
            mid: [s.mid[0] - tpl_center[0], s.mid[1] - tpl_center[1]],
            entity_idx: s.entity_idx,
            in_block: s.in_block,
        })
        .collect();
    let local_circs: Vec<Circ2> = tpl_circs
        .iter()
        .map(|c| Circ2 {
            c: [c.c[0] - tpl_center[0], c.c[1] - tpl_center[1]],
            r: c.r,
            entity_idx: c.entity_idx,
            in_block: c.in_block,
        })
        .collect();
    let local_samples = sample_geometry_points(&local_segs, &local_circs, MAX_TEMPLATE_SAMPLES);
    if local_samples.is_empty() {
        return Err(CadError::invalid_args("EmptyTemplate: failed to sample template geometry"));
    }

    let all_segs = &index.segs;
    let all_circs = &index.circs;
    let seg_tree = &index.seg_tree;
    let circ_tree = &index.circ_tree;

    // Pick 3 spread landmark points on the local template for fast hypothesis pre-filtering
    let mut landmarks: Vec<[f64; 2]> = Vec::with_capacity(4);
    for &idx in &[0usize, local_samples.len() / 3, (local_samples.len() * 2) / 3] {
        if let Some(&p) = local_samples.get(idx) {
            landmarks.push(p);
        }
    }

    let (scale_min, scale_max) = if allow_scale {
        let lo = opts.scale_band.0.clamp(0.10, 0.99);
        let hi = opts.scale_band.1.clamp(1.01, 10.0);
        (lo, hi)
    } else {
        (0.94_f64, 1.06_f64)
    };
    let mirror_modes: &[bool] = if allow_mirror {
        &[false, true]
    } else {
        &[false]
    };

    // Propose candidate similarity transforms using highest-discriminability anchor primitive.
    // Keep one primary slot per dedup cell across the whole drawing so a dense concentric cell
    // cannot exhaust `MAX_CANDIDATE_HYPOTHESES` and drop valid matches elsewhere; secondary
    // complete-ring fits sharing an occupied cell fill only the remaining capacity.
    let mut hypotheses: Vec<Sim2D> = Vec::new();
    let mut extra_ring_hyps: Vec<Sim2D> = Vec::new();
    let mut extra_ring_capped = false;
    // Same shared-center test as `offset_circle` below: a template is a ring stack exactly when
    // no circle carries an orientation. A template whose rings are off-center by drafting noise
    // is eccentric and is proposed from circle pairs, which outrank zero-angle fallbacks.
    let rings = local_segs.is_empty()
        && local_circs.len() > 1
        && local_circs.iter().all(|c| circles_share_center(&local_circs[0], c))
        && local_circs.iter().any(|c| c.r != local_circs[0].r);
    let mut seeded = HashSet::new();
    // Per cell: hypothesis slot, proposal kind, and (for `Located`) its cached template fit.
    let mut seen_grid: HashMap<_, (usize, Proposal, Option<(usize, f64)>)> = HashMap::new();
    // Forward fit of a located transform over the template samples, at the scoring tolerance:
    // (samples that land on drawing geometry, summed squared miss distance clamped at `tol`).
    // Two located proposals in one cell are not interchangeable: an anchor mapped onto the
    // wrong equal-length edge can pass the looser landmark pre-filter yet sit ~0.07 x diag off
    // and fail `min_score`, so the cell keeps the better fit instead of the first one scanned.
    // Charged like one hypothesis's forward-recall pass in scoring below; `None` once the
    // shared work budget is spent.
    let located_fit = |sim: &Sim2D| -> Option<(usize, f64)> {
        if !budget.try_consume(8) {
            return None;
        }
        let tol = (tpl_diag * sim.scale * FWD_RECALL_TOL_FRAC).max(1e-3);
        let tol_sq = tol * tol;
        let mut hits = 0usize;
        let mut residual = 0.0_f64;
        for &p in &local_samples {
            let wp = sim.apply(p);
            let env = AABB::from_corners([wp[0] - tol, wp[1] - tol], [wp[0] + tol, wp[1] + tol]);
            let mut best = f64::INFINITY;
            for n in seg_tree.locate_in_envelope_intersecting(env) {
                best = best.min(point_to_segment_dist_sq(wp, &all_segs[n.data]));
            }
            for n in circ_tree.locate_in_envelope_intersecting(env) {
                let c = &all_circs[n.data];
                let gap = ((wp[0] - c.c[0]).hypot(wp[1] - c.c[1]) - c.r).abs();
                best = best.min(gap * gap);
            }
            if best <= tol_sq {
                hits += 1;
            }
            residual += best.min(tol_sq);
        }
        Some((hits, residual))
    };
    // Complete ring fits already proposed, by exact transform. Two different fits can share a
    // grid cell: 10.2/5.1 and 10/5 around one center fall in one scale bin. Seed order says
    // nothing about which one is the symbol, so every distinct fit is scored and NMS keeps the
    // best; only a repeat of the same fit (e.g. from another noisy probe) is skipped.
    let mut ring_fits: HashSet<(u64, [u64; 2])> = HashSet::new();
    let mut propose = |sim: Sim2D, kind: Proposal| -> bool {
        if !sim.scale.is_finite() || sim.scale < scale_min || sim.scale > scale_max {
            return true;
        }
        let fit = (sim.scale.to_bits(), center_key([sim.tx, sim.ty]));
        if kind == Proposal::CompleteRing && !ring_fits.insert(fit) {
            return true;
        }
        let scale_bin = (sim.scale * 20.0).round() as i16;
        // Ring proposals in one scale bin need one spatial grid. Dividing by
        // each radius ratio instead can alias centers arbitrarily far apart.
        let grid_scale = if rings {
            f64::from(scale_bin) / 20.0
        } else {
            sim.scale
        };
        let cell = (tpl_diag * grid_scale * HYPOTHESIS_CELL_FRAC).max(MIN_HYPOTHESIS_CELL);
        let c_w = sim.apply([0.0, 0.0]);
        let key = (
            (c_w[0] / cell).round() as i64,
            (c_w[1] / cell).round() as i64,
            (normalize_deg(sim.rot_rad) / 5.0).round() as i16,
            scale_bin,
            sim.mirror_y,
        );
        match seen_grid.entry(key) {
            Entry::Vacant(cell) => {
                if hypotheses.len() == MAX_CANDIDATE_HYPOTHESES {
                    return false;
                }
                cell.insert((hypotheses.len(), kind, None));
                hypotheses.push(sim);
            }
            Entry::Occupied(mut cell) => {
                let (slot, held, held_fit) = cell.get_mut();
                if kind > *held {
                    // A weaker proposal (e.g. a lone nearby circle's zero-angle fallback)
                    // claimed this cell first.
                    hypotheses[*slot] = sim;
                    *held = kind;
                    *held_fit = None;
                } else if kind == Proposal::Located && *held == Proposal::Located {
                    // Keep the better-fitting transform; exact ties fall back to a geometric
                    // order, so scan (entity) order never decides which one is scored.
                    let cached_fit = *held_fit;
                    let old_fit = match cached_fit {
                        Some(fit) => fit,
                        None => match located_fit(&hypotheses[*slot]) {
                            Some(fit) => {
                                *held_fit = Some(fit);
                                fit
                            }
                            None => return false,
                        },
                    };
                    let Some(new_fit) = located_fit(&sim) else {
                        return false;
                    };
                    let better = new_fit
                        .0
                        .cmp(&old_fit.0)
                        .then_with(|| old_fit.1.total_cmp(&new_fit.1))
                        .then_with(|| cmp_sim(&hypotheses[*slot], &sim))
                        .is_gt();
                    if better {
                        hypotheses[*slot] = sim;
                        *held_fit = Some(new_fit);
                    }
                } else if kind == Proposal::CompleteRing && *held == Proposal::CompleteRing {
                    // Another distinct complete fit in an already-occupied cell: hold in the
                    // secondary queue so it never crowds out primary cells elsewhere on the sheet.
                    if extra_ring_hyps.len() < MAX_CANDIDATE_HYPOTHESES {
                        extra_ring_hyps.push(sim);
                    } else {
                        extra_ring_capped = true;
                    }
                }
                // Otherwise the held proposal of an equal or stronger kind stays.
            }
        }
        true
    };

    // Always seed the exact identity hypothesis at the original sample center
    propose(Sim2D {
        scale: 1.0,
        cos_t: 1.0,
        sin_t: 0.0,
        mirror_y: false,
        tx: tpl_center[0],
        ty: tpl_center[1],
        rot_rad: 0.0,
    }, if rings { Proposal::CompleteRing } else { Proposal::Located });

    let mut capped = 'propose: {
    if let Some(&anchor_c) = local_circs.first() {
        // Circle-anchored proposal (fastest & highest discriminability for valves/sprinklers/lights!)
        let anchor_seg_opt = local_segs.first().copied();
        // Radius order can put concentric rings before the orientation-bearing feature.
        // Pick the non-degenerate circle with the largest center-to-anchor lever arm
        // to minimize angular error amplification without any heuristic cutoff.
        // Ties keep the earlier (larger-radius) circle.
        let offset_circle = local_circs
            .iter()
            .skip(1)
            .filter_map(|&c| {
                let distance = (c.c[0] - anchor_c.c[0]).hypot(c.c[1] - anchor_c.c[1]);
                (distance.is_finite() && !circles_share_center(&anchor_c, &c))
                    .then_some((c, distance))
            })
            .fold(None::<(Circ2, f64)>, |best, (c, d)| match best {
                Some((_, bd)) if d <= bd => best,
                _ => Some((c, d)),
            });
        for dc in all_circs {
            let s = dc.r / anchor_c.r;
            if s < scale_min || s > scale_max {
                continue;
            }
            // Exact duplicates share one seed; a noisy center gets its own, charged per probe.
            if rings && seeded.insert(center_key(dc.c)) {
                let band = (scale_min, scale_max);
                let Some(seeds) = ring_seeds(index, dc, &local_circs, band, budget) else {
                    break 'propose true;
                };
                for seed in seeds {
                    if !propose(seed, Proposal::CompleteRing) {
                        break 'propose true;
                    }
                }
            }
            let mut push_hyp = |sim| propose(sim, Proposal::Located);
            if let Some(aseg) = anchor_seg_opt {
                // Find nearby drawing segments around this circle to lock rotation
                let search_r = tpl_diag * s * 1.15;
                let env = AABB::from_corners(
                    [dc.c[0] - search_r, dc.c[1] - search_r],
                    [dc.c[0] + search_r, dc.c[1] + search_r],
                );
                let expected_len = aseg.len * s;
                for node in seg_tree.locate_in_envelope_intersecting(env) {
                    if !budget.try_consume(1) {
                        break 'propose true;
                    }
                    let ds = all_segs[node.data];
                    if (ds.len - expected_len).abs() > expected_len * 0.12 {
                        continue;
                    }
                    for &mir in mirror_modes {
                        if let Some(sim) = Sim2D::from_segment_pair(aseg.a, aseg.b, ds.a, ds.b, mir)
                        {
                            let mapped_c = sim.apply(anchor_c.c);
                            if (mapped_c[0] - dc.c[0]).hypot(mapped_c[1] - dc.c[1])
                                <= tpl_diag * sim.scale * 0.12
                            {
                                if !push_hyp(sim) { break 'propose true; }
                            }
                        }
                        if let Some(sim) = Sim2D::from_segment_pair(aseg.a, aseg.b, ds.b, ds.a, mir)
                        {
                            let mapped_c = sim.apply(anchor_c.c);
                            if (mapped_c[0] - dc.c[0]).hypot(mapped_c[1] - dc.c[1])
                                <= tpl_diag * sim.scale * 0.12
                            {
                                if !push_hyp(sim) { break 'propose true; }
                            }
                        }
                    }
                }
            } else {
                let mut paired_for_dc = false;
                if let Some((c1, distance)) = offset_circle {
                    let search_r = distance * s * 1.25;
                    let env = AABB::from_corners(
                        [dc.c[0] - search_r, dc.c[1] - search_r],
                        [dc.c[0] + search_r, dc.c[1] + search_r],
                    );
                    for node in circ_tree.locate_in_envelope_intersecting(env) {
                        if !budget.try_consume(1) {
                            break 'propose true;
                        }
                        let dc1 = all_circs[node.data];
                        if (dc1.r - c1.r * s).abs() > c1.r * s * 0.12 {
                            continue;
                        }
                        // Coincident centers (including `dc` itself) yield a degenerate pair.
                        if circles_share_center(dc, &dc1) {
                            continue;
                        }
                        for &mir in mirror_modes {
                            if let Some(sim) =
                                Sim2D::from_segment_pair(anchor_c.c, c1.c, dc.c, dc1.c, mir)
                            {
                                // Only suppress the zero-angle fallback when the pair's scale
                                // agrees with the anchor-circle radius scale `s` (same 12% ratio
                                // tolerance used on `dc1.r` above) as well as `scale_min..=scale_max`.
                                if sim.scale.is_finite()
                                    && sim.scale >= scale_min
                                    && sim.scale <= scale_max
                                    && (sim.scale - s).abs() <= s * 0.12
                                {
                                    paired_for_dc = true;
                                    if !push_hyp(sim) { break 'propose true; }
                                }
                            }
                        }
                    }
                }
                // Fall back to the rotation-invariant seed when no non-degenerate partner matched
                // (e.g. a template with tiny drafting drift vs an exactly concentric copy). It is
                // a guess, so a located pair or complete ring fit in the same cell displaces it.
                if !paired_for_dc {
                    if !propose(Sim2D {
                        scale: s,
                        cos_t: 1.0,
                        sin_t: 0.0,
                        mirror_y: false,
                        tx: dc.c[0] - s * anchor_c.c[0],
                        ty: dc.c[1] - s * anchor_c.c[1],
                        rot_rad: 0.0,
                    }, Proposal::Fallback) { break 'propose true; }
                }
            }
        }
    } else if let Some(&anchor_s) = local_segs.first() {
        // Segment-anchored proposal (longest feature segment)
        let mut push_hyp = |sim| propose(sim, Proposal::Located);
        for ds in all_segs {
            let s = ds.len / anchor_s.len;
            if s < scale_min || s > scale_max {
                continue;
            }
            for &mir in mirror_modes {
                for &(qa, qb) in &[(ds.a, ds.b), (ds.b, ds.a)] {
                    if !budget.try_consume(1) {
                        break 'propose true;
                    }
                    let Some(sim) = Sim2D::from_segment_pair(anchor_s.a, anchor_s.b, qa, qb, mir)
                    else {
                        continue;
                    };
                    // Fast landmark pre-filter via R*-Tree before accepting hypothesis
                    let tol = (tpl_diag * sim.scale * 0.08).max(1e-3);
                    let mut hit_all = true;
                    for &lm in &landmarks {
                        let wp = sim.apply(lm);
                        let env =
                            AABB::from_corners([wp[0] - tol, wp[1] - tol], [wp[0] + tol, wp[1] + tol]);
                        let tol_sq = tol * tol;
                        let hit = seg_tree
                            .locate_in_envelope_intersecting(env)
                            .any(|n| point_to_segment_dist_sq(wp, &all_segs[n.data]) <= tol_sq);
                        if !hit {
                            hit_all = false;
                            break;
                        }
                    }
                    if hit_all {
                        if !push_hyp(sim) { break 'propose true; }
                    }
                }
            }
        }
    }

    false
    };
    let remaining_hyps = MAX_CANDIDATE_HYPOTHESES.saturating_sub(hypotheses.len());
    if extra_ring_capped || extra_ring_hyps.len() > remaining_hyps {
        capped = true;
    }
    hypotheses.extend(extra_ring_hyps.into_iter().take(remaining_hyps));
    // Score every hypothesis via symmetric nearest-neighbor verification.
    // Source handle/layer provenance is collected *after* NMS picks winning matches,
    // so dense overlapping cells never materialize millions of discarded handle copies.
    struct PendingMatch {
        item: SymbolMatchItem,
        reported: [f64; 4],
        sim: Sim2D,
        tol: f64,
        bx0: f64,
        by0: f64,
        bx1: f64,
        by1: f64,
    }
    let mut raw_matches: Vec<PendingMatch> = Vec::new();
    for sim in hypotheses {
        if !budget.try_consume(8) {
            capped = true;
            break;
        }
        let tol = (tpl_diag * sim.scale * FWD_RECALL_TOL_FRAC).max(1e-3);
        let tol_sq = tol * tol;

        // Sample envelope for scoring and suppression only.
        let mut bx0 = f64::INFINITY;
        let mut by0 = f64::INFINITY;
        let mut bx1 = f64::NEG_INFINITY;
        let mut by1 = f64::NEG_INFINITY;
        let mut mapped_samples = Vec::with_capacity(local_samples.len());
        for &p in &local_samples {
            let wp = sim.apply(p);
            bx0 = bx0.min(wp[0]);
            by0 = by0.min(wp[1]);
            bx1 = bx1.max(wp[0]);
            by1 = by1.max(wp[1]);
            mapped_samples.push(wp);
        }
        if !(bx0.is_finite() && by0.is_finite() && bx1.is_finite() && by1.is_finite()) {
            continue;
        }

        // 1. Forward recall: template -> drawing via R*-Tree point envelopes (branch-and-bound
        // early stop, avoiding O(|local_segs|) linear scans and Vec allocations on rejected
        // hypotheses in dense SHX-stroked / hatched blueprints).
        let n_fwd = mapped_samples.len();
        let min_fwd_hits = ((min_score * 0.85) * (n_fwd as f64)).ceil() as usize;
        let max_fwd_misses = n_fwd.saturating_sub(min_fwd_hits);
        let mut hit_fwd = 0usize;
        let mut miss_fwd = 0usize;
        for &wp in &mapped_samples {
            let pt_env =
                AABB::from_corners([wp[0] - tol, wp[1] - tol], [wp[0] + tol, wp[1] + tol]);
            let hit_s = seg_tree
                .locate_in_envelope_intersecting(pt_env)
                .any(|n| point_to_segment_dist_sq(wp, &all_segs[n.data]) <= tol_sq);
            let hit_c = !hit_s
                && circ_tree
                    .locate_in_envelope_intersecting(pt_env)
                    .any(|n| point_near_circle(wp, &all_circs[n.data], tol));
            if hit_s || hit_c {
                hit_fwd += 1;
            } else {
                miss_fwd += 1;
                if miss_fwd > max_fwd_misses {
                    break;
                }
            }
        }
        let forward_recall = (hit_fwd as f64) / (n_fwd as f64);
        if forward_recall < min_score * 0.85 {
            continue;
        }

        let query_env =
            AABB::from_corners([bx0 - tol, by0 - tol], [bx1 + tol, by1 + tol]);
        let local_seg_idxs: Vec<usize> = seg_tree
            .locate_in_envelope_intersecting(query_env)
            .map(|n| n.data)
            .collect();
        let local_circ_idxs: Vec<usize> = circ_tree
            .locate_in_envelope_intersecting(query_env)
            .map(|n| n.data)
            .collect();
        // Charge the shared work budget for the actual neighbor candidates scanned in this box.
        if !budget.try_consume(local_seg_idxs.len().saturating_add(local_circ_idxs.len())) {
            capped = true;
            break;
        }
        if local_seg_idxs.is_empty() && local_circ_idxs.is_empty() {
            continue;
        }

        // 2. Local precision: drawing geometry inside tight bbox -> transformed template
        let mapped_segs: Vec<Seg2> = local_segs
            .iter()
            .map(|s| {
                let a = sim.apply(s.a);
                let b = sim.apply(s.b);
                Seg2 {
                    a,
                    b,
                    len: s.len * sim.scale,
                    mid: [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])],
                    entity_idx: None,
                    in_block: false,
                }
            })
            .collect();
        let mapped_circs: Vec<Circ2> = local_circs
            .iter()
            .map(|c| Circ2 {
                c: sim.apply(c.c),
                r: c.r * sim.scale,
                entity_idx: None,
                in_block: false,
            })
            .collect();

        let tight_d_segs: Vec<Seg2> = local_seg_idxs
            .iter()
            .map(|&i| all_segs[i])
            .filter(|s| {
                // Only penalize segments whose midpoint lies inside the symbol box AND length isn't a long host pipe/wall
                s.mid[0] >= bx0 - tol
                    && s.mid[0] <= bx1 + tol
                    && s.mid[1] >= by0 - tol
                    && s.mid[1] <= by1 + tol
                    && s.len <= tpl_diag * sim.scale * 1.45
            })
            .collect();
        let tight_d_circs: Vec<Circ2> = local_circ_idxs
            .iter()
            .map(|&i| all_circs[i])
            .filter(|c| {
                c.c[0] >= bx0 - tol
                    && c.c[0] <= bx1 + tol
                    && c.c[1] >= by0 - tol
                    && c.c[1] <= by1 + tol
                    && c.r <= tpl_diag * sim.scale * 0.8
            })
            .collect();

        let d_samples = sample_geometry_points(&tight_d_segs, &tight_d_circs, 120);
        let local_precision = if d_samples.is_empty() {
            1.0
        } else {
            let n_rev = d_samples.len();
            let req_prec = ((min_score - 0.70 * forward_recall) / 0.30).clamp(0.0, 1.0);
            let min_rev_hits = (req_prec * (n_rev as f64)).floor() as usize;
            let max_rev_misses = n_rev.saturating_sub(min_rev_hits);
            let mut hit_rev = 0usize;
            let mut miss_rev = 0usize;
            for &dp in &d_samples {
                let hs = mapped_segs
                    .iter()
                    .any(|ms| point_to_segment_dist_sq(dp, ms) <= tol_sq);
                let hc = !hs
                    && mapped_circs
                        .iter()
                        .any(|mc| point_near_circle(dp, mc, tol));
                if hs || hc {
                    hit_rev += 1;
                } else {
                    miss_rev += 1;
                    if miss_rev > max_rev_misses {
                        break;
                    }
                }
            }
            (hit_rev as f64) / (n_rev as f64)
        };

        let score = 0.70 * forward_recall + 0.30 * local_precision;
        if score < min_score {
            continue;
        }
        if opts.strict_local_precision && local_precision < min_score * 0.78 {
            continue;
        }

        let center = sim.apply([0.0, 0.0]);
        let is_sample = (center[0] - tpl_center[0]).hypot(center[1] - tpl_center[1])
            <= tpl_diag * 0.25
            && (sim.scale - 1.0).abs() <= 0.08;
        let in_legend = opts.legend_bboxes.iter().any(|tb| {
            let pad = (tb[2] - tb[0]).abs().max((tb[3] - tb[1]).abs()) * 0.02;
            center[0] >= tb[0] - pad
                && center[0] <= tb[2] + pad
                && center[1] >= tb[1] - pad
                && center[1] <= tb[3] + pad
        });

        let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
        let item = SymbolMatchItem {
            index: 0,
            center: [r3(center[0]), r3(center[1])],
            bbox: [r3(bx0), r3(by0), r3(bx1), r3(by1)],
            rotation_deg: normalize_deg(sim.rot_rad),
            scale: r3(sim.scale),
            mirrored: sim.mirror_y,
            score: (score * 10_000.0).round() / 10_000.0,
            forward_recall: (forward_recall * 10_000.0).round() / 10_000.0,
            local_precision: (local_precision * 10_000.0).round() / 10_000.0,
            is_sample,
            in_legend,
            source_handles: Vec::new(),
            source_layers: Vec::new(),
        };
        // Sampling may miss circle extrema or skip a segment endpoint. Use the
        // unrounded transform, not the rounded scale and angle in the response.
        let reported = if report_geometry {
            compute_geom_bbox(&mapped_segs, &mapped_circs)
                .map(|bbox| bbox.map(r3))
                .filter(|bbox| bbox.iter().all(|v| v.is_finite()))
                .unwrap_or(item.bbox)
        } else {
            item.bbox
        };
        raw_matches.push(PendingMatch {
            item,
            reported,
            sim,
            tol,
            bx0,
            by0,
            bx1,
            by1,
        });
    }

    // Run NMS on lightweight candidates first, then populate provenance only for winners.
    let mut kept_pending = suppress_overlapping_matches(raw_matches, |p| (&p.item, p.reported));
    for p in &mut kept_pending {
        p.item.bbox = p.reported;
    }
    if !index.handles.is_empty() {
        for p in &mut kept_pending {
            let (handles, layers) = collect_match_provenance(
                index,
                &local_segs,
                &local_circs,
                p.sim,
                p.tol,
                tpl_diag,
                [p.bx0, p.by0, p.bx1, p.by1],
            );
            p.item.source_handles = handles;
            p.item.source_layers = layers;
        }
    }
    let kept: Vec<SymbolMatchItem> = kept_pending.into_iter().map(|p| p.item).collect();
    let total_matches = kept.len();
    let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
    // Reuse the registered frozen reason code for both candidate-count and work-budget limits.
    let degraded_reasons = if capped {
        vec!["hypothesis_cap_reached"]
    } else {
        Vec::new()
    };
    Ok(SymbolMatchOutcome {
        ok: true,
        layout: index.active_layout.clone(),
        template: SymbolTemplateStats {
            sample_bbox: [r3(sb[0]), r3(sb[1]), r3(sb[2]), r3(sb[3])],
            width: r3(tpl_w),
            height: r3(tpl_h),
            segment_count: tpl_segs.len(),
            circle_count: tpl_circs.len(),
            sample_points: local_samples.len(),
        },
        min_score,
        allow_scale,
        allow_mirror,
        total_matches,
        returned: total_matches,
        truncated: capped,
        degraded_reasons,
        matches: kept,
    })
}

fn collect_match_provenance(
    index: &SceneGeomIndex,
    local_segs: &[Seg2],
    local_circs: &[Circ2],
    sim: Sim2D,
    tol: f64,
    tpl_diag: f64,
    box_bounds: [f64; 4],
) -> (Vec<String>, Vec<String>) {
    let [bx0, by0, bx1, by1] = box_bounds;
    let tol_sq = tol * tol;
    let query_env = AABB::from_corners([bx0 - tol, by0 - tol], [bx1 + tol, by1 + tol]);
    let mapped_segs: Vec<Seg2> = local_segs
        .iter()
        .map(|s| {
            let a = sim.apply(s.a);
            let b = sim.apply(s.b);
            Seg2 {
                a,
                b,
                len: s.len * sim.scale,
                mid: [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])],
                entity_idx: None,
                in_block: false,
            }
        })
        .collect();
    let mapped_circs: Vec<Circ2> = local_circs
        .iter()
        .map(|c| Circ2 {
            c: sim.apply(c.c),
            r: c.r * sim.scale,
            entity_idx: None,
            in_block: false,
        })
        .collect();
    let mut handle_set: BTreeSet<String> = BTreeSet::new();
    let mut layer_set: BTreeSet<String> = BTreeSet::new();
    for node in index.seg_tree.locate_in_envelope_intersecting(query_env) {
        let s = index.segs[node.data];
        if !(s.mid[0] >= bx0 - tol
            && s.mid[0] <= bx1 + tol
            && s.mid[1] >= by0 - tol
            && s.mid[1] <= by1 + tol
            && s.len <= tpl_diag * sim.scale * 1.45)
        {
            continue;
        }
        let Some(ei) = s.entity_idx else {
            continue;
        };
        let hits_tpl = mapped_segs.iter().any(|ms| {
            point_to_segment_dist_sq(s.mid, ms) <= tol_sq
                && (point_to_segment_dist_sq(s.a, ms) <= tol_sq * 2.0
                    || point_to_segment_dist_sq(s.b, ms) <= tol_sq * 2.0)
        }) || mapped_circs
            .iter()
            .any(|mc| point_near_circle(s.mid, mc, tol));
        if hits_tpl {
            if let Some(h) = index.handles.get(ei).filter(|h| !h.is_empty()) {
                handle_set.insert(h.clone());
            }
            if let Some(l) = index.layers.get(ei).filter(|l| !l.is_empty()) {
                layer_set.insert(l.clone());
            }
        }
    }
    for node in index.circ_tree.locate_in_envelope_intersecting(query_env) {
        let c = index.circs[node.data];
        if !(c.c[0] >= bx0 - tol
            && c.c[0] <= bx1 + tol
            && c.c[1] >= by0 - tol
            && c.c[1] <= by1 + tol
            && c.r <= tpl_diag * sim.scale * 0.8)
        {
            continue;
        }
        let Some(ei) = c.entity_idx else {
            continue;
        };
        let hits_tpl = mapped_circs.iter().any(|mc| {
            (c.c[0] - mc.c[0]).hypot(c.c[1] - mc.c[1]) <= tol * 1.5
                && (c.r - mc.r).abs() <= tol * 1.5
        });
        if hits_tpl {
            if let Some(h) = index.handles.get(ei).filter(|h| !h.is_empty()) {
                handle_set.insert(h.clone());
            }
            if let Some(l) = index.layers.get(ei).filter(|l| !l.is_empty()) {
                layer_set.insert(l.clone());
            }
        }
    }
    (handle_set.into_iter().collect(), layer_set.into_iter().collect())
}

fn suppress_overlapping_matches<T>(
    mut raw_matches: Vec<T>,
    view: impl Fn(&T) -> (&SymbolMatchItem, [f64; 4]),
) -> Vec<T> {
    // Sort highest score first (tie-break: non-mirrored & closest to 0° rotation). Scores are
    // discrete hit rates, so equal-score, equal-pose overlapping candidates from neighbouring
    // cells are common; they fall back to a geometric order (center, as in the final `kept`
    // sort, then scale and bbox), so which one survives NMS never follows hypothesis insertion
    // order, i.e. the drawing scan order.
    raw_matches.sort_by(|lhs, rhs| {
        let (a, _) = view(lhs);
        let (b, _) = view(rhs);
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.mirrored.cmp(&b.mirrored))
            .then_with(|| a.rotation_deg.total_cmp(&b.rotation_deg))
            .then_with(|| a.center[0].total_cmp(&b.center[0]))
            .then_with(|| a.center[1].total_cmp(&b.center[1]))
            .then_with(|| a.scale.total_cmp(&b.scale))
            .then_with(|| {
                a.bbox.iter().zip(&b.bbox).fold(std::cmp::Ordering::Equal, |acc, (x, y)| {
                    acc.then_with(|| x.total_cmp(y))
                })
            })
    });

    // Non-Maximum Suppression (NMS)
    let mut kept: Vec<T> = Vec::new();
    for cand in raw_matches {
        let (m, _) = view(&cand);
        let diag_m = (m.bbox[2] - m.bbox[0]).hypot(m.bbox[3] - m.bbox[1]).max(1e-6);
        let suppressed = kept.iter().any(|prev| {
            let (k, _) = view(prev);
            let d = (m.center[0] - k.center[0]).hypot(m.center[1] - k.center[1]);
            d < diag_m * 0.45 || bbox_iou(m.bbox, k.bbox) > 0.35
        });
        if !suppressed {
            kept.push(cand);
        }
    }
    // Sort deterministically (score desc, center_x asc, center_y asc); callers apply `reported` bbox.
    kept.sort_by(|lhs, rhs| {
        let (a, _) = view(lhs);
        let (b, _) = view(rhs);
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.center[0].total_cmp(&b.center[0]))
            .then_with(|| a.center[1].total_cmp(&b.center[1]))
    });
    kept
}

/// Top-level file entrypoint for geometric template matching (`match-symbol` / `query --like-bbox`).
#[allow(clippy::too_many_arguments)]
pub fn match_symbol_file_rs(
    path_str: &str,
    sample_bbox: [f64; 4],
    layout_arg: &str,
    auto_rotate: bool,
    min_score: f64,
    allow_scale: bool,
    allow_mirror: bool,
    layers: &[String],
    limit: usize,
) -> Result<SymbolMatchOutcome, CadError> {
    let page = match_symbol_file_paged_rs(
        path_str, sample_bbox, layout_arg, auto_rotate, min_score, allow_scale, allow_mirror,
        layers, 0, limit,
    )?;
    Ok(page.outcome)
}

/// Match a file and return a page of globally ranked symbols.
#[allow(clippy::too_many_arguments)]
pub fn match_symbol_file_paged_rs(
    path_str: &str,
    sample_bbox: [f64; 4],
    layout_arg: &str,
    auto_rotate: bool,
    min_score: f64,
    allow_scale: bool,
    allow_mirror: bool,
    layers: &[String],
    offset: usize,
    limit: usize,
) -> Result<SymbolMatchPage, CadError> {
    let path = Path::new(path_str);
    let (doc, _probe, _hit) = load_cached_doc(path)?;
    let prepared = PreparedLayout::prepare(&doc, path, layout_arg, auto_rotate, true)?;
    let Some(sb) = prepared.smart_bbox else {
        let sx0 = sample_bbox[0].min(sample_bbox[2]);
        let sy0 = sample_bbox[1].min(sample_bbox[3]);
        let sx1 = sample_bbox[0].max(sample_bbox[2]);
        let sy1 = sample_bbox[1].max(sample_bbox[3]);
        let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
        return Ok(SymbolMatchOutcome {
            ok: true,
            layout: prepared.decoded_layout,
            template: SymbolTemplateStats {
                sample_bbox: [r3(sx0), r3(sy0), r3(sx1), r3(sy1)],
                width: r3((sx1 - sx0).abs()),
                height: r3((sy1 - sy0).abs()),
                segment_count: 0,
                circle_count: 0,
                sample_points: 0,
            },
            min_score,
            allow_scale,
            allow_mirror,
            total_matches: 0,
            returned: 0,
            truncated: false,
            degraded_reasons: vec!["empty_drawing"],
            matches: Vec::new(),
        }
        .into_page(offset, limit));
    };
    let span = (sb.2 - sb.0).abs().max((sb.3 - sb.1).abs()).max(1.0);
    let opts = RichBuildOptions {
        px_per_unit: (1600.0 / span).max(1e-4),
        cull_bbox: None,
        view_span_world: span * 2.0,
        allow_subpixel_cull: false,
        allow_mega_guard: false,
        text_only: false,
        expand_complex_linetypes: false,
        generate_hatch_patterns: false,
        decode_rasters: false,
        shx_dir: None,
        layer_filter: None,
        include_nonplot: false,
        skip_acis_wireframe: false,
        shaded_3d_handles: None,
        allow_raster_lod: false,
    };
    let ir = build_rich_scene_ir_prepared(&doc, path, &prepared, &opts);
    let matches = ranked_matches(&ir, sample_bbox, min_score, allow_scale, allow_mirror, layers)?;
    Ok(matches.into_page(offset, limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Line};
    use acadrust::{CadDocument, EntityType, Vector3};

    #[test]
    fn ring_seeds_charge_only_occupied_radius_octaves() {
        // Template 10/5 over a 0.1..10 scale band spans about nine radius octaves, but the
        // drawing only has circles in three of them (5, 10 and a far-off 60).
        let mut doc = CadDocument::new();
        for (cx, radius) in [(0., 5.), (0., 10.), (1000., 60.)] {
            let ring = Circle::from_coords(cx, 0., 0., radius);
            doc.add_entity(EntityType::Circle(ring)).unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let index = SceneGeomIndex::from_rich_ir(&ir, None);
        let circle = |r: f64| Circ2 { c: [0., 0.], r, entity_idx: None, in_block: false };
        let template = [circle(10.), circle(5.)];
        let probe = circle(10.);
        let limit = 1_000;
        let budget = MatchWorkBudget::new(limit);
        let seeds = ring_seeds(&index, &probe, &template, (0.1, 10.0), &budget).unwrap();
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].scale, 1.);
        // 3 occupied octaves x 9 cells, the 2 rings in the probe's cells, and one template
        // ring check for each of the 2 candidate outer rings (10 fits, 5 misses 2.5).
        let used = limit - budget.remaining.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(used, 3 * 9 + 2 + 2);
        assert!(!budget.is_exhausted());
    }

    #[test]
    fn overlapping_single_circles_do_not_exhaust_the_ring_budget() {
        let mut doc = CadDocument::new();
        for x in [0., 300.] {
            for r in [5., 10.] {
                let ring = Circle::from_coords(x, 0., 0., r);
                doc.add_entity(EntityType::Circle(ring)).unwrap();
            }
        }
        // Every bounding box contains all 500 centers, but no two share a center.
        for i in 0..500 {
            let x = 100. + f64::from(i) / 100.;
            let circle = Circle::from_coords(x, 0., 0., 10.);
            doc.add_entity(EntityType::Circle(circle)).unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let result = match_symbol_in_ir(
            &ir, [-11., -11., 11., 11.], 0.99, false, false, &[], 0,
        ).unwrap();
        assert_eq!(result.total_matches, 2);
        assert_eq!(result.matches[0].center, [0., 0.]);
        assert_eq!(result.matches[1].center, [300., 0.]);
        assert!(!result.truncated);
    }

    #[test]
    fn close_ring_radii_do_not_exhaust_the_budget_before_the_last_copy() {
        let mut doc = CadDocument::new();
        for group in 0..8 {
            for i in (0..128).rev() {
                let radius = 10. - f64::from(i) / 100_000.;
                let ring = Circle::from_coords(100. * f64::from(group), 0., 0., radius);
                doc.add_entity(EntityType::Circle(ring)).unwrap();
            }
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let result = match_symbol_in_ir(
            &ir, [-11., -11., 11., 11.], 0.99, true, false, &[], 0,
        ).unwrap();
        assert_eq!(result.total_matches, 8);
        assert!(!result.truncated);
        for m in &result.matches {
            let x = m.center[0];
            assert_eq!(m.bbox, [x - 10., -10., x + 10., 10.]);
        }
    }

    #[test]
    fn concentric_copies_keep_their_scale_and_bounds_in_either_ring_order() {
        for radii in [[8., 9., 10.], [9.8, 9.9, 10.]] {
            for reversed in [false, true] {
                let mut doc = CadDocument::new();
                // A 0.98 fallback at 4900 and an exact fit at 5000 used to
                // share a key because each used its own spatial cell width.
                let copies = [
                    (0., 1.), (100., 1.), (200., 1.5), (300., 0.5),
                    (400., 1.), (4900., 1.), (5000., 1.),
                ];
                for (x, scale) in copies {
                    let mut rings = radii.to_vec();
                    if x == 400. {
                        rings.push(10.1); // A nearby outer ring is not part of the symbol.
                    }
                    if reversed {
                        rings.reverse();
                    }
                    for radius in rings {
                        let ring = Circle::from_coords(x, 0., 0., radius * scale);
                        doc.add_entity(EntityType::Circle(ring)).unwrap();
                    }
                }
                let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
                    .unwrap();
                let result = match_symbol_in_ir(
                    &ir, [-11., -11., 11., 11.], 0.99, true, false, &[], 0,
                ).unwrap();
                assert_eq!(result.total_matches, copies.len());
                assert!(!result.truncated);
                for (m, (x, scale)) in result.matches.iter().zip(copies) {
                    let r = 10. * scale;
                    assert_eq!(m.center, [x, 0.]);
                    assert_eq!(m.score, 1.);
                    assert_eq!(m.scale, scale, "x={x}, radii={radii:?}, reversed={reversed}");
                    assert_eq!(m.bbox, [x - r, -r, x + r, r]);
                }
            }
        }
    }

    #[test]
    fn a_nearby_single_circle_cannot_displace_a_complete_ring_fit() {
        for x in [100.5, 102.] {
            let mut doc = CadDocument::new();
            for (cx, radius) in [(0., 5.), (0., 10.), (x, 10.2), (103.5, 5.), (103.5, 10.)] {
                let ring = Circle::from_coords(cx, 0., 0., radius);
                doc.add_entity(EntityType::Circle(ring)).unwrap();
            }
            let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
                .unwrap();
            let result = match_symbol_in_ir(
                &ir, [-11., -11., 11., 11.], 0.8, false, false, &[], 0,
            ).unwrap();
            assert_eq!(result.total_matches, 2, "distractor at {x}");
            assert_eq!(result.matches[1].center, [103.5, 0.]);
            assert_eq!(result.matches[1].scale, 1.);
            assert!(!result.truncated);
        }
    }

    #[test]
    fn ring_seed_accepts_drafting_noise_on_a_copy_of_an_exact_template() {
        // The template 10/5 is exactly concentric; the copy's 5 ring sits 0.0036 off, inside
        // the 0.005 ring-group tolerance of the 5 ring. Without it the copy gets no complete
        // seed and the distractor's zero-angle guess can hold the copy's grid cell.
        for x in [100.5, 102.] {
            let mut doc = CadDocument::new();
            let rings = [
                (0., 0., 10.),
                (0., 0., 5.),
                (x, 0., 10.2),
                (103.5, 0., 10.),
                (103.503, -0.002, 5.),
            ];
            for (cx, cy, radius) in rings {
                let ring = Circle::from_coords(cx, cy, 0., radius);
                doc.add_entity(EntityType::Circle(ring)).unwrap();
            }
            let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
                .unwrap();
            let result = match_symbol_in_ir(
                &ir, [-11., -11., 11., 11.], 0.8, false, false, &[], 0,
            ).unwrap();
            assert_eq!(result.total_matches, 2, "distractor at {x}: {:?}", result.matches);
            assert_eq!(result.matches[1].center, [103.5, 0.]);
            assert_eq!(result.matches[1].scale, 1.);
            assert!(!result.truncated);
        }
    }

    #[test]
    fn ring_group_window_covers_the_rounding_floor_far_from_the_origin() {
        // At x = 1e13 the shared-center rounding floor (~8.9e-3) spans about nine 1e-3 cells of
        // the 0.5..1 octave, so a 3x3 window would miss a ring `circles_share_center` accepts.
        let x = 1e13;
        let ring = |cx: f64, r: f64| Circ2 { c: [cx, 0.], r, entity_idx: None, in_block: false };
        let (probe, partner) = (ring(x, 0.8), ring(x + 6e-3, 0.6));
        let index = SceneGeomIndex::build_trees(
            String::new(), Vec::new(), vec![probe, partner], Vec::new(), Vec::new(),
        );
        let distance = (partner.c[0] - probe.c[0]).hypot(partner.c[1] - probe.c[1]);
        assert!(distance > 3. * CenterGrid::size(-1), "{distance}");
        assert!(circles_share_center(&probe, &partner));
        let circle = |r: f64| Circ2 { c: [0., 0.], r, entity_idx: None, in_block: false };
        let budget = MatchWorkBudget::default();
        let seeds = ring_seeds(&index, &probe, &[circle(0.8), circle(0.6)], (0.94, 1.06), &budget)
            .unwrap();
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].scale, 1.);
    }

    #[test]
    fn neighbor_scan_consumes_work_budget_on_dense_ring_cell() {
        let mut doc = CadDocument::new();
        // Template 10/5 at origin, plus a tight cluster of slightly varying concentric 10/5 pairs
        // around x = 200 sharing one hypothesis cell.
        for (cx, r) in [(0., 10.), (0., 5.)] {
            doc.add_entity(EntityType::Circle(Circle::from_coords(cx, 0., 0., r))).unwrap();
        }
        for i in 0..40 {
            let s = 1.0 + (i as f64) * 0.0005;
            doc.add_entity(EntityType::Circle(Circle::from_coords(200., 0., 0., 10. * s))).unwrap();
            doc.add_entity(EntityType::Circle(Circle::from_coords(200., 0., 0., 5. * s))).unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let index = SceneGeomIndex::from_rich_ir(&ir, None);
        let tpl_segs = Vec::new();
        let tpl_circs = vec![
            Circ2 { c: [0., 0.], r: 10., entity_idx: None, in_block: false },
            Circ2 { c: [0., 0.], r: 5., entity_idx: None, in_block: false },
        ];
        // Budget covers proposal + flat 8-unit checks, so only charging neighbor scans caps it.
        let opts = MatchOptions {
            min_score: 0.8,
            allow_scale: true,
            scale_band: (0.8, 1.25),
            allow_mirror: false,
            strict_local_precision: false,
            legend_bboxes: &[],
        };
        let budget = MatchWorkBudget::new(1_200);
        let out = match_template_from_geoms_with_budget(
            &index, [-11., -11., 11., 11.], tpl_segs, tpl_circs, MatchRequest::Example(opts), &budget,
        )
        .unwrap();
        assert!(out.truncated, "dense cell neighbor scans must trip budget: {out:?}");
        assert!(budget.is_exhausted(), "neighbor scan must exhaust the shared budget");
        assert_eq!(out.degraded_reasons, ["hypothesis_cap_reached"]);
    }

    #[test]
    fn a_located_pair_displaces_a_lone_circle_fallback_in_its_cell() {
        // Template and copy both draw the 5 ring 0.0036 off the 10 ring, a real offset under
        // `circles_share_center`, so the template is eccentric and the copy is proposed from the
        // circle pair. The distractor's zero-angle guess lands in the same cell at x = 102 and
        // must not shadow that located fit.
        let (dx, dy) = (0.003, -0.002);
        for x in [100.5, 102.] {
            let mut doc = CadDocument::new();
            let rings = [
                (0., 0., 10.),
                (dx, dy, 5.),
                (x, 0., 10.2),
                (103.5, 0., 10.),
                (103.5 + dx, dy, 5.),
            ];
            for (cx, cy, radius) in rings {
                let ring = Circle::from_coords(cx, cy, 0., radius);
                doc.add_entity(EntityType::Circle(ring)).unwrap();
            }
            let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
                .unwrap();
            let result = match_symbol_in_ir(
                &ir, [-11., -11., 11., 11.], 0.8, false, false, &[], 0,
            ).unwrap();
            assert_eq!(result.total_matches, 2, "distractor at {x}");
            assert_eq!(result.matches[1].center, [103.5, 0.]);
            assert_eq!(result.matches[1].scale, 1.);
            assert!(!result.truncated);
        }
    }

    #[test]
    fn proportionally_nested_rings_count_once_at_their_best_fit() {
        // Template 10/5; the copy at 200 draws 20/10/5, so 20/10 (scale 2) and 10/5 (scale 1)
        // are both complete seeds. Scoring, not seed order, picks one: 20/10 leaves only the
        // 5 ring unexplained, 10/5 leaves the 20 ring. Without scaling only 10/5 is in band.
        for (allow_scale, scale) in [(false, 1.), (true, 2.)] {
            for reversed in [false, true] {
                let mut rings = vec![(0., 10.), (0., 5.), (200., 20.), (200., 10.), (200., 5.)];
                if reversed {
                    rings.reverse();
                }
                let mut doc = CadDocument::new();
                for (cx, radius) in rings {
                    let ring = Circle::from_coords(cx, 0., 0., radius);
                    doc.add_entity(EntityType::Circle(ring)).unwrap();
                }
                let ir = crate::rich_ir::build_rich_scene_ir(
                    &doc, Path::new(""), "Model", false, None,
                )
                .unwrap();
                let result = match_symbol_in_ir(
                    &ir, [-11., -11., 11., 11.], 0.8, allow_scale, false, &[], 0,
                ).unwrap();
                let ctx = format!("allow_scale={allow_scale}, reversed={reversed}");
                assert_eq!(result.total_matches, 2, "{ctx}");
                assert!(!result.truncated, "{ctx}");
                for (m, (x, s)) in result.matches.iter().zip([(0., 1.), (200., scale)]) {
                    let r = 10. * s;
                    assert_eq!(m.center, [x, 0.], "{ctx}");
                    assert_eq!(m.scale, s, "{ctx}");
                    assert_eq!(m.bbox, [x - r, -r, x + r, r], "{ctx}");
                }
            }
        }
    }

    #[test]
    fn same_bin_complete_ring_fits_are_all_scored() {
        // Template 10/5. At 200 the drawing has 10/5/3.5 and, 0.001 off, 10.2/5.1. Both are
        // complete seeds (scale 1.00 and 1.02) in one scale bin, center cell and rotation, and
        // the larger outer ring seeds first. Keeping only the first fit per cell lost 10/5 under
        // the default 0.94..1.06 band; every distinct fit must reach scoring.
        for reversed in [false, true] {
            let mut rings = vec![
                (0., 10.), (0., 5.),
                (200., 10.), (200., 5.), (200., 3.5),
                (200.001, 10.2), (200.001, 5.1),
            ];
            if reversed {
                rings.reverse();
            }
            let mut doc = CadDocument::new();
            for (cx, radius) in rings {
                let ring = Circle::from_coords(cx, 0., 0., radius);
                doc.add_entity(EntityType::Circle(ring)).unwrap();
            }
            let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
                .unwrap();
            let result = match_symbol_in_ir(
                &ir, [-11., -11., 11., 11.], 0.99, false, false, &[], 0,
            ).unwrap();
            let ctx = format!("reversed={reversed}, matches={:?}", result.matches);
            assert_eq!(result.total_matches, 2, "{ctx}");
            assert!(!result.truncated, "{ctx}");
            let copy = &result.matches[1];
            assert_eq!(copy.center, [200., 0.], "{ctx}");
            assert_eq!(copy.scale, 1., "{ctx}");
            assert_eq!(copy.score, 1., "{ctx}");
        }
    }

    #[test]
    fn segment_distances_agree_for_dimensions_and_symbols() {
        for (a, b, p, distance) in [
            ([0., 0.], [4., 4.], [2., 0.], 2_f64.sqrt()),
            ([3., 4.], [3., 4.], [0., 0.], 5.),
            ([0., 0.], [1e-10, 0.], [1e-10, 0.], 1e-10),
            ([0., 0.], [2e-9, 0.], [2e-9, 0.], 0.),
            ([1e16, 0.], [1., 0.], [-2., 0.], 3.),
            ([1., 0.], [1e16, 0.], [-2., 0.], 3.),
        ] {
            let line = Seg2 {
                a,
                b,
                len: (b[0] - a[0]).hypot(b[1] - a[1]),
                mid: [0.; 2],
                entity_idx: None,
                in_block: false,
            };
            let d = crate::point_to_segment_dist(p[0], p[1], a, b);
            let squared = point_to_segment_dist_sq(p, &line);
            assert_eq!((d, squared.sqrt()), (distance, distance), "{a:?} {b:?} {p:?}");
        }
    }

    /// Helper: draw a bow-tie valve symbol (two triangles meeting at origin + circle)
    /// rotated by `deg`, scaled by `scale`, mirrored across X if `mir`, translated to `(ox, oy)`.
    fn add_exploded_valve(
        doc: &mut CadDocument,
        ox: f64,
        oy: f64,
        deg: f64,
        scale: f64,
        mir: bool,
    ) {
        let rad = deg.to_radians();
        let (cr, sr) = (rad.cos(), rad.sin());
        let xform = |x: f64, y: f64| -> Vector3 {
            let yy = if mir { -y } else { y };
            let rx = scale * (cr * x - sr * yy);
            let ry = scale * (sr * x + cr * yy);
            Vector3::new(ox + rx, oy + ry, 0.0)
        };
        // Asymmetric valve-with-side-actuator silhouette so rotation & mirror are clearly distinct
        let edges = [
            ((-10.0, -6.0), (-10.0, 6.0)),
            ((-10.0, 6.0), (10.0, -6.0)),
            ((10.0, -6.0), (10.0, 6.0)),
            ((10.0, 6.0), (-10.0, -6.0)),
            ((0.0, 0.0), (0.0, 12.0)),
            ((0.0, 12.0), (12.0, 12.0)),
            ((12.0, 12.0), (12.0, 4.0)),
            ((12.0, 4.0), (4.0, 4.0)),
        ];
        for ((x0, y0), (x1, y1)) in edges {
            let mut l = Line::default();
            l.start = xform(x0, y0);
            l.end = xform(x1, y1);
            doc.add_entity(EntityType::Line(l)).unwrap();
        }
        let mut c = Circle::default();
        c.center = xform(0.0, 0.0);
        c.radius = 2.5 * scale;
        doc.add_entity(EntityType::Circle(c)).unwrap();
    }

    /// Tolerant comparisons for match outputs that go through trig and scoring.
    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-6
    }

    fn near_deg(a: f64, b: f64) -> bool {
        let d = (a - b).rem_euclid(360.);
        d.min(360. - d) <= 1e-6
    }

    fn near_pt(a: [f64; 2], b: [f64; 2]) -> bool {
        near(a[0], b[0]) && near(a[1], b[1])
    }

    #[test]
    fn circle_template_uses_an_offset_center_beyond_concentric_rings() {
        for offset in [true, false] {
            let mut doc = CadDocument::new();
            for x in [0., 100., 200.] {
                for radius in [10., 9.] {
                    let ring = Circle::from_coords(x, 0., 0., radius);
                    doc.add_entity(EntityType::Circle(ring)).unwrap();
                }
                if offset {
                    let (cx, cy) = if x == 200. { (x, 26.) } else { (x + 26., 0.) };
                    let mark = Circle::from_coords(cx, cy, 0., 8.);
                    doc.add_entity(EntityType::Circle(mark)).unwrap();
                }
            }
            let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
                .unwrap();
            let result = match_symbol_in_ir(
                &ir, [-11., -11., 35., 11.], 0.99, false, false, &[], 0,
            ).unwrap();
            assert_eq!(result.total_matches, 3, "{:?}", result.matches);
            assert!(!result.truncated);
            if offset {
                assert!(result.matches.iter().any(|m| {
                    near_pt(m.center, [200., 12.]) && near_deg(m.rotation_deg, 90.) && near(m.score, 1.)
                }), "{:?}", result.matches);
            } else {
                assert!(result.matches.iter().all(|m| near_deg(m.rotation_deg, 0.)), "{:?}", result.matches);
            }
        }
    }

    #[test]
    fn circle_template_ignores_drafting_noise_on_a_near_concentric_ring() {
        // Each r9 ring sits 1e-3 off its r10 ring in the same world direction, so it carries
        // no orientation. An absolute 1e-4 cutoff took it as the direction circle and left
        // the rotated instance with only a 0 degree hypothesis.
        let mut doc = CadDocument::new();
        for x in [0., 100., 200.] {
            for (cx, radius) in [(x, 10.), (x + 1e-3, 9.)] {
                let ring = Circle::from_coords(cx, 0., 0., radius);
                doc.add_entity(EntityType::Circle(ring)).unwrap();
            }
            let (cx, cy) = if x == 200. { (x, 26.) } else { (x + 26., 0.) };
            let mark = Circle::from_coords(cx, cy, 0., 8.);
            doc.add_entity(EntityType::Circle(mark)).unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let result = match_symbol_in_ir(
            &ir, [-11., -11., 35., 11.], 0.99, false, false, &[], 0,
        ).unwrap();
        assert_eq!(result.total_matches, 3, "{:?}", result.matches);
        assert!(!result.truncated);
        assert!(result.matches.iter().any(|m| {
            near_pt(m.center, [200., 12.]) && near_deg(m.rotation_deg, 90.) && m.score >= 0.99
        }), "{:?}", result.matches);
    }

    #[test]
    fn circle_template_of_near_concentric_rings_stays_rotation_invariant() {
        // Template rings drift 1e-5 apart with no real offset mark; one instance is exactly
        // concentric and one drifts 1e-3 the other way. None of these offsets carries an angle,
        // so every instance must come from the rotation-invariant seed instead of a circle pair.
        let mut doc = CadDocument::new();
        for (x, dx, dy) in [(0., 1e-5, 0.), (100., 0., 0.), (200., 0., 1e-3)] {
            for (cx, cy, radius) in [(x, 0., 10.), (x + dx, dy, 9.)] {
                let ring = Circle::from_coords(cx, cy, 0., radius);
                doc.add_entity(EntityType::Circle(ring)).unwrap();
            }
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let result = match_symbol_in_ir(
            &ir, [-11., -11., 11., 11.], 0.99, false, false, &[], 0,
        ).unwrap();
        assert_eq!(result.total_matches, 3, "{:?}", result.matches);
        assert!(!result.truncated);
        for x in [0., 100., 200.] {
            assert!(
                result.matches.iter().any(|m| (m.center[0] - x).abs() < 0.01 && m.center[1].abs() < 0.01),
                "{x}: {:?}",
                result.matches
            );
        }
    }

    #[test]
    fn shared_center_check_uses_ieee_rounding_floor_not_radius_fraction() {
        let circle = |x: f64, r: f64| Circ2 { c: [x, 0.], r, entity_idx: None, in_block: false };
        // Exact coincidence and sub-floor drift near origin stay degenerate.
        assert!(circles_share_center(&circle(0., 10.), &circle(0., 9.)));
        assert!(circles_share_center(&circle(0., 10.), &circle(1e-10, 9.)));
        // Real small offsets are preserved even between two large rings (previously collapsed
        // when 1e-3 * min(r_a, r_b) = 0.999 > 0.5).
        // Huge radii near the origin must not inflate the center-coordinate rounding floor.
        assert!(!circles_share_center(&circle(0., 1e16), &circle(1., 1e16)));
        assert!(!circles_share_center(&circle(0., 1000.), &circle(0.5, 999.)));
        assert!(!circles_share_center(&circle(0., 10.), &circle(1e-5, 9.)));
        // Far from the origin, coordinate-scale IEEE-754 rounding still counts as coincident.
        assert!(circles_share_center(&circle(1e9, 10.), &circle(1e9 + 5e-7, 9.)));
        // Non-finite distances never form a valid orientation vector.
        assert!(circles_share_center(&circle(f64::NAN, 10.), &circle(0., 9.)));
        assert!(circles_share_center(&circle(0., 0.), &circle(0., 0.)));
        assert!(!circles_share_center(&circle(0., 0.), &circle(1e-6, 0.)));
    }

    #[test]
    fn circle_template_keeps_small_real_offset_between_two_large_rings() {
        // Two large rings (r=1000 and r=999) with a real 0.5 center offset were previously
        // collapsed to concentric by 1e-3 * 999 = 0.999. Removing the heuristic preserves 90°.
        let mut doc = CadDocument::new();
        for (ox, oy, dx, dy) in [(0., 0., 0.5, 0.), (3000., 0., 0., 0.5)] {
            doc.add_entity(EntityType::Circle(Circle::from_coords(ox, oy, 0., 1000.)))
                .unwrap();
            doc.add_entity(EntityType::Circle(Circle::from_coords(
                ox + dx,
                oy + dy,
                0.,
                999.,
            )))
            .unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let result = match_symbol_in_ir(
            &ir,
            [-1005., -1005., 1005., 1005.],
            0.99,
            false,
            false,
            &[],
            0,
        )
        .unwrap();
        assert_eq!(result.total_matches, 2, "{:?}", result.matches);
        assert!(
            result
                .matches
                .iter()
                .any(|m| (m.center[0] - 3000.).abs() < 1.0 && near_deg(m.rotation_deg, 90.) && m.score >= 0.99),
            "{:?}",
            result.matches
        );
    }

    #[test]
    fn circle_template_keeps_small_real_offset_on_large_radius_anchor() {
        // R=1000 gives tpl_diag > 2828, so a diagonal-fraction cutoff of 1e-3 (> 2.8)
        // dropped the real 0.5 center offset. Max lever arm preserves exact 90° matching.
        let mut doc = CadDocument::new();
        for (ox, oy, dx, dy) in [(0., 0., 0.5, 0.), (3000., 0., 0., 0.5)] {
            doc.add_entity(EntityType::Circle(Circle::from_coords(ox, oy, 0., 1000.)))
                .unwrap();
            doc.add_entity(EntityType::Circle(Circle::from_coords(
                ox + dx,
                oy + dy,
                0.,
                5.,
            )))
            .unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let result = match_symbol_in_ir(
            &ir,
            [-1005., -1005., 1005., 1005.],
            0.99,
            false,
            false,
            &[],
            0,
        )
        .unwrap();
        assert_eq!(result.total_matches, 2, "{:?}", result.matches);
        assert!(
            result
                .matches
                .iter()
                .any(|m| (m.center[0] - 3000.).abs() < 1.0 && near_deg(m.rotation_deg, 90.) && m.score >= 0.99),
            "{:?}",
            result.matches
        );
    }

    #[test]
    fn wrong_distance_circle_within_scale_band_does_not_suppress_zero_angle_fallback() {
        // With allow_scale=true (0.25..=4.0), a 3.5x drifted partner passes scale_min..=scale_max
        // yet disagrees with the anchor-radius scale s=1.0; it must not suppress the 0° seed.
        let mut doc = CadDocument::new();
        for (x, dx, dy) in [(0., 1e-5, 0.), (100., 0., 3.5e-5)] {
            doc.add_entity(EntityType::Circle(Circle::from_coords(x, 0., 0., 10.)))
                .unwrap();
            doc.add_entity(EntityType::Circle(Circle::from_coords(
                x + dx,
                dy,
                0.,
                9.,
            )))
            .unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let result = match_symbol_in_ir(
            &ir, [-11., -11., 11., 11.], 0.99, true, false, &[], 0,
        )
        .unwrap();
        assert_eq!(result.total_matches, 2, "{:?}", result.matches);
        assert!(
            result
                .matches
                .iter()
                .any(|m| (m.center[0] - 100.).abs() < 0.01 && near_deg(m.rotation_deg, 0.) && m.score >= 0.99),
            "{:?}",
            result.matches
        );
    }

    #[test]
    fn circle_pair_proposals_draw_from_the_work_budget() {
        // A dense field of anchor-sized circles whose neighbourhoods hold only wrong-radius
        // circles: every R-tree visit is rejected, so no hypothesis is added beyond the seed.
        let mut doc = CadDocument::new();
        for i in 0_u32..20 {
            let anchor = Circle::from_coords(1000. + f64::from(i) * 0.5, 0., 0., 10.);
            doc.add_entity(EntityType::Circle(anchor)).unwrap();
        }
        for j in 0_u32..40 {
            let dot = Circle::from_coords(1000. + f64::from(j), 5., 0., 1.);
            doc.add_entity(EntityType::Circle(dot)).unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let index = SceneGeomIndex::from_rich_ir(&ir, None);
        let circle = |x: f64, r: f64| Circ2 { c: [x, 0.], r, entity_idx: None, in_block: false };
        let run = |budget: &MatchWorkBudget| {
            let opts = MatchOptions {
                min_score: 0.99,
                allow_scale: false,
                scale_band: (0.25, 4.0),
                allow_mirror: false,
                strict_local_precision: false,
                legend_bboxes: &[],
            };
            let template = vec![circle(0., 10.), circle(0., 9.), circle(26., 8.)];
            match_template_from_geoms_with_budget(
                &index, [-11., -11., 35., 11.], Vec::new(), template, opts, budget,
            )
            .unwrap()
        };

        let tight = MatchWorkBudget::new(200);
        let capped = run(&tight);
        assert!(capped.truncated);
        assert_eq!(capped.degraded_reasons, ["hypothesis_cap_reached"]);
        assert!(tight.is_exhausted());

        let roomy = run(&MatchWorkBudget::default());
        assert!(!roomy.truncated);
        assert!(roomy.degraded_reasons.is_empty());
        assert_eq!(roomy.total_matches, 0);
    }

    #[test]
    fn test_match_symbol_finds_rotated_mirrored_scaled_exploded_valves() {
        let mut doc = CadDocument::new();
        // 4 exploded valves: 0°, 90°, 180°+scale 1.5x, 45°+mirrored
        add_exploded_valve(&mut doc, 50.0, 50.0, 0.0, 1.0, false);
        add_exploded_valve(&mut doc, 200.0, 50.0, 90.0, 1.0, false);
        add_exploded_valve(&mut doc, 350.0, 80.0, 180.0, 1.5, false);
        add_exploded_valve(&mut doc, 500.0, 50.0, 45.0, 1.0, true);

        // Add unrelated distractor rectangle & long pipe passing through valve 2
        let mut pipe = Line::from_coords(120.0, 50.0, 0.0, 280.0, 50.0, 0.0);
        pipe.common.layer = "0".to_string();
        doc.add_entity(EntityType::Line(pipe)).unwrap();
        for ((x0, y0), (x1, y1)) in [
            ((50.0, 200.0), (150.0, 200.0)),
            ((150.0, 200.0), (150.0, 260.0)),
            ((150.0, 260.0), (50.0, 260.0)),
            ((50.0, 260.0), (50.0, 200.0)),
        ] {
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
        }

        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();

        // 1. Rigid match (allow_scale=false, allow_mirror=false) -> finds valve 1 (0°) and valve 2 (90° on pipe)
        let rigid = match_symbol_in_ir(&ir, [38.0, 42.0, 64.0, 64.0], 0.88, false, false, &[], 0)
            .unwrap();
        assert_eq!(rigid.total_matches, 2, "rigid={:?}", rigid.matches);

        // 2. Full invariant match (allow_scale=true, allow_mirror=true) -> finds all 4 valves with score ~1.0, 0 distractors
        let full =
            match_symbol_in_ir(&ir, [38.0, 42.0, 64.0, 64.0], 0.88, true, true, &[], 0).unwrap();
        assert_eq!(full.total_matches, 4, "full={:?}", full.matches);
        assert!(full.matches.iter().all(|m| m.score >= 0.98), "full={:?}", full.matches);
        // Valve local bbox center is (+1, +3), so rotated bbox centers are exact:
        // 90° around (200, 50) -> (197, 51); 180°*1.5 around (350, 80) -> (348.5, 75.5); 45° mirrored around (500, 50) -> (497.17, 51.41)
        assert!(full.matches.iter().any(|m| (m.center[0] - 197.0).abs() < 1.0 && (m.center[1] - 51.0).abs() < 1.0));
        assert!(full
            .matches
            .iter()
            .any(|m| (m.center[0] - 348.5).abs() < 1.0 && (m.scale - 1.5).abs() < 0.05));
        assert!(full
            .matches
            .iter()
            .any(|m| (m.center[0] - 500.0).abs() < 4.0 && m.mirrored));
    }

    #[test]
    fn symbol_page_cap_and_search_cap_are_independent() {
        let mut doc = CadDocument::new();
        for i in 0..=MAX_CANDIDATE_HYPOTHESES {
            let mut circle = Circle::default();
            circle.center = Vector3::new((i % 100) as f64 * 60., (i / 100) as f64 * 60., 0.);
            circle.radius = 3.;
            doc.add_entity(EntityType::Circle(circle)).unwrap();
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let ranked = ranked_matches(&ir, [-5., -5., 5., 5.], 0.85, false, false, &[]).unwrap();
        assert_eq!(ranked.total_matches, MAX_CANDIDATE_HYPOTHESES);
        let first = ranked.clone().into_page(0, 0);
        assert_eq!(first.outcome.returned, MAX_RETURNED_MATCHES);
        assert_eq!(first.next_offset, Some(MAX_RETURNED_MATCHES));
        let last = ranked.into_page(MAX_RETURNED_MATCHES, usize::MAX);
        assert_eq!(last.outcome.matches[0].index, MAX_RETURNED_MATCHES + 1);
        assert_eq!(last.next_offset, None);
        assert!(last.outcome.truncated);
        assert_eq!(last.outcome.degraded_reasons, ["hypothesis_cap_reached"]);
    }

    #[test]
    fn example_bounds_cover_circle_extrema_without_changing_suppression() {
        let mut doc = CadDocument::new();
        for i in 0..6 {
            let x = f64::from(i) * 30.;
            // The second row lies just outside the sampled suppression distance.
            for (cx, cy) in [(x, 0.), (x, 77.025), (800., x)] {
                let circle = Circle::from_coords(cx, cy, 0., 10.);
                doc.add_entity(EntityType::Circle(circle)).unwrap();
            }
        }
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let hits = match_symbol_in_ir(
            &ir, [-11., -11., 161., 11.], 0.99, false, false, &[], 0,
        ).unwrap();
        assert_eq!(hits.total_matches, 3);
        assert!(hits.matches.iter().all(|m| m.score == 1. && m.scale == 1.));
        // Thirty samples per circle miss the two extrema perpendicular to the row.
        assert_eq!(hits.matches[0].bbox, [-10., -10., 160., 10.]);
        assert_eq!(hits.matches[1].bbox, [-10., 67.025, 160., 87.025]);
        assert_eq!(hits.matches[2].bbox, [790., -10., 810., 160.]);
    }

    #[test]
    fn test_match_symbol_segment_only_parking_stalls() {
        let mut doc = CadDocument::new();
        // 3 U-shaped parking stalls (no circles!) at 0°, 90°, 270°
        let add_stall = |d: &mut CadDocument, ox: f64, oy: f64, deg: f64| {
            let rad = deg.to_radians();
            let (cr, sr) = (rad.cos(), rad.sin());
            let pt = |x: f64, y: f64| Vector3::new(ox + cr * x - sr * y, oy + sr * x + cr * y, 0.0);
            for ((x0, y0), (x1, y1)) in [
                ((-12.0, 0.0), (-12.0, 25.0)),
                ((-12.0, 25.0), (12.0, 25.0)),
                ((12.0, 25.0), (12.0, 0.0)),
                ((-6.0, 12.0), (6.0, 12.0)), // inner bar
            ] {
                let mut l = Line::default();
                l.start = pt(x0, y0);
                l.end = pt(x1, y1);
                d.add_entity(EntityType::Line(l)).unwrap();
            }
        };
        add_stall(&mut doc, 50.0, 50.0, 0.0);
        add_stall(&mut doc, 150.0, 50.0, 90.0);
        add_stall(&mut doc, 250.0, 80.0, 270.0);

        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let res = match_symbol_in_ir(&ir, [36.0, 48.0, 64.0, 77.0], 0.88, false, false, &[], 0)
            .unwrap();
        assert_eq!(res.total_matches, 3, "stalls={:?}", res.matches);
    }

    fn assert_match_err(res: Result<SymbolMatchOutcome, CadError>, code: &str, msg: &str) {
        let err = res.unwrap_err();
        assert_eq!((err.code().as_str(), err.to_string().as_str()), (code, msg));
    }

    #[test]
    fn unusable_sample_box_reports_typed_errors() {
        let mut doc = CadDocument::new();
        add_exploded_valve(&mut doc, 50.0, 50.0, 0.0, 1.0, false);
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let run = |bbox, min_score, layers: &[String]| {
            match_symbol_in_ir(&ir, bbox, min_score, false, false, layers, 0)
        };
        let valve = [38.0, 42.0, 64.0, 64.0];
        assert_match_err(
            run([0.0, 0.0, f64::NAN, 1.0], 0.85, &[]),
            "INVALID_BBOX",
            "InvalidBBox: sample_bbox must contain finite coordinates",
        );
        assert_match_err(
            run([5.0, 5.0, 5.0, 5.0], 0.85, &[]),
            "INVALID_BBOX",
            "InvalidBBox: sample_bbox has zero area",
        );
        assert_match_err(
            run(valve, 1.5, &[]),
            "INVALID_ARGS",
            "InvalidArgs: --min-score must be finite and in [0.0..1.0] (got 1.5)",
        );
        assert_match_err(
            run([900.0, 900.0, 901.0, 901.0], 0.85, &[]),
            "INVALID_ARGS",
            "InvalidArgs: EmptyTemplate: no vector segments or circles found inside sample_bbox [900.0, 900.0, 901.0, 901.0]",
        );
        // The same box is fine without the layer filter, so the box itself is not at fault.
        assert_eq!(run(valve, 0.85, &[]).unwrap().total_matches, 1);
        assert_match_err(
            run(valve, 0.85, &["NO-SUCH-LAYER".to_string()]),
            "INVALID_ARGS",
            "InvalidArgs: EmptyTemplate: no vector segments or circles found inside sample_bbox [38.0, 42.0, 64.0, 64.0]",
        );
    }

    #[test]
    fn zero_length_template_reports_invalid_args() {
        let mut doc = CadDocument::new();
        add_exploded_valve(&mut doc, 50.0, 50.0, 0.0, 1.0, false);
        let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .unwrap();
        let index = SceneGeomIndex::from_rich_ir(&ir, None);
        let point = Seg2 {
            a: [50.0, 50.0],
            b: [50.0, 50.0],
            len: 0.0,
            mid: [50.0, 50.0],
            entity_idx: None,
            in_block: false,
        };
        let opts = MatchOptions {
            min_score: 0.85,
            allow_scale: false,
            scale_band: (0.25, 4.0),
            allow_mirror: false,
            strict_local_precision: false,
            legend_bboxes: &[],
        };
        assert_match_err(
            match_template_from_geoms_with_budget(
                &index,
                [49.0, 49.0, 51.0, 51.0],
                vec![point],
                Vec::new(),
                opts,
                &MatchWorkBudget::default(),
            ),
            "INVALID_ARGS",
            "InvalidArgs: EmptyTemplate: failed to sample template geometry",
        );
    }

    #[test]
    fn nms_tie_between_overlapping_equal_candidates_ignores_insertion_order() {
        // PR #1850 review: two neighbouring-cell candidates with the same score, pose and
        // mirroring overlap; which one NMS keeps must follow geometry, not scan order.
        let item = |cx: f64| SymbolMatchItem {
            index: 0,
            center: [cx, 0.0],
            bbox: [cx - 5.0, -5.0, cx + 5.0, 5.0],
            rotation_deg: 0.0,
            scale: 1.0,
            mirrored: false,
            score: 0.9,
            forward_recall: 0.9,
            local_precision: 0.9,
            is_sample: false,
            in_legend: false,
            source_handles: Vec::new(),
            source_layers: Vec::new(),
        };
        for order in [[1.0, 0.0], [0.0, 1.0]] {
            let raw: Vec<SymbolMatchItem> = order.iter().map(|&cx| item(cx)).collect();
            let kept = suppress_overlapping_matches(raw, |m| (m, m.bbox));
            let centers: Vec<[f64; 2]> = kept.iter().map(|m| m.center).collect();
            assert_eq!(centers, vec![[0.0, 0.0]], "input order {order:?}");
        }
    }
}
