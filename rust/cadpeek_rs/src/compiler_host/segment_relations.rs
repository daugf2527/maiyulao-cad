//! Pure Euclidean 2D segment relation analysis (`doc.segmentRelations(opts)`):
//! - Exact native lengths for ARC and bulged polyline spans. Circular arcs take part in
//!   deduplication, pairing and cross-layer matching with analytic geometry (`curve`), so a
//!   curved run follows the same rules as a straight one. Short arcs test their endpoint
//!   tangents against transverse lines and arcs.
//! - Optional bbox clipping (Liang-Barsky for lines, angular intervals for curves) on a
//!   half-open window `[xmin, xmax) x [ymin, ymax)` with the far extent of the measured
//!   geometry owned by the zone that ends there, so a span lying on a seam shared by two
//!   adjacent zones is owned by exactly one (`#1110`),
//! - Short-cap candidate separation by the segment's **native** (pre-clip) length
//!   (`source length <= max_cap_len`). A long segment shortened only because the `bbox` cut
//!   it stays a main segment, so per-zone lengths add up to the whole (`#880`); such cut
//!   stubs are reported on their own as `clip_short_*`,
//! - Endpoint topology of each short-cap candidate on its own layer (`short_cap_bridged_*`
//!   closes two transverse strands, `short_cap_dangling_*` touches one, `short_cap_isolated_*`
//!   touches none), judged on the unclipped drawing,
//! - Same-layer collinear overlap deduplication (`<= collinear_tol`): a symmetric test on the
//!   actual overlap of two pieces, applied as an order-independent greedy representative cover
//!   (no transitive chaining, no gap bridging, so `unique_len <= main_len`),
//! - Opposite-face parallel pairing across an explicit distance band (`[min_gap, max_gap]`),
//! - Cross-layer proximity matching (`against_layers`, within `against_max_gap`).
//!
//! Pairing and cross-layer matching measure the perpendicular distance pointwise inside the
//! projected overlap of two near-parallel segments and credit only the length where that
//! distance stays inside the band, never an endpoint average of the whole partner segment.
//!
//! Completely domain-agnostic: zero hardcoded layer names or physical thickness heuristics.

use super::doc_handle::{parse_bbox_opt, parse_string_list};
use super::geometry_audit::{scene_bbox, FlatSegment};
use crate::scene_ir::NormalizedScene;
use crate::CadError;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};

mod curve;
mod native;

#[derive(Debug, Clone)]
struct SegVec {
    layer: String,
    layer_low: String,
    a: [f64; 2],
    b: [f64; 2],
    ux: f64,
    uy: f64,
    /// Length inside the analysis window (after `bbox` clipping).
    len: f64,
    /// Native length of the source segment before any `bbox` clipping.
    src_len: f64,
    /// `true` when the `bbox` trimmed part of the source segment away.
    clipped: bool,
}

#[derive(Debug, Clone)]
struct RelationsCfg {
    target_layers: HashSet<String>,
    against_layers: HashSet<String>,
    bbox: Option<ClipWindow>,
    parallel_gap: Option<[f64; 2]>,
    max_cap_len: f64,
    collinear_tol: f64,
    cos_tol: f64,
    against_max_gap: f64,
    same_layer_only: bool,
}

#[derive(Debug, Clone, Default)]
struct LayerAccum {
    raw_count: usize,
    raw_len: f64,
    short_cap_count: usize,
    short_cap_len: f64,
    short_cap_bridged_count: usize,
    short_cap_bridged_len: f64,
    short_cap_dangling_count: usize,
    short_cap_dangling_len: f64,
    short_cap_isolated_count: usize,
    short_cap_isolated_len: f64,
    clipped_count: usize,
    clipped_len: f64,
    clipped_src_len: f64,
    clip_short_count: usize,
    clip_short_len: f64,
    main_count: usize,
    main_len: f64,
    unique_count: usize,
    unique_len: f64,
    paired_face_len: f64,
    against_matched_len: f64,
    /// Unique length on non-circular (affinely distorted) arcs: deduplicated against the
    /// same support only, never paired or matched.
    affine_arc_len: f64,
}

impl LayerAccum {
    fn record_span(&mut self, source: f64, len: f64, clipped: bool, max_cap_len: f64) {
        self.raw_count += 1;
        self.raw_len += len;
        if clipped {
            self.clipped_count += 1;
            self.clipped_len += len;
            self.clipped_src_len += source;
        }
        if source <= max_cap_len {
            self.short_cap_count += 1;
            self.short_cap_len += len;
        } else {
            self.main_count += 1;
            self.main_len += len;
            if clipped && len <= max_cap_len {
                self.clip_short_count += 1;
                self.clip_short_len += len;
            }
        }
    }

    fn add(&mut self, o: &LayerAccum) {
        self.raw_count += o.raw_count;
        self.raw_len += o.raw_len;
        self.short_cap_count += o.short_cap_count;
        self.short_cap_len += o.short_cap_len;
        self.short_cap_bridged_count += o.short_cap_bridged_count;
        self.short_cap_bridged_len += o.short_cap_bridged_len;
        self.short_cap_dangling_count += o.short_cap_dangling_count;
        self.short_cap_dangling_len += o.short_cap_dangling_len;
        self.short_cap_isolated_count += o.short_cap_isolated_count;
        self.short_cap_isolated_len += o.short_cap_isolated_len;
        self.clipped_count += o.clipped_count;
        self.clipped_len += o.clipped_len;
        self.clipped_src_len += o.clipped_src_len;
        self.clip_short_count += o.clip_short_count;
        self.clip_short_len += o.clip_short_len;
        self.main_count += o.main_count;
        self.main_len += o.main_len;
        self.unique_count += o.unique_count;
        self.unique_len += o.unique_len;
        self.paired_face_len += o.paired_face_len;
        self.against_matched_len += o.against_matched_len;
        self.affine_arc_len += o.affine_arc_len;
    }
}

/// Topological role of a short-cap candidate, read from how many of its endpoints touch a
/// transverse (non-parallel) segment on the same layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapTopology {
    /// Both endpoints touch transverse strands: a genuine closing cap between two runs.
    Bridged,
    /// Exactly one endpoint touches: a tick or stub hanging off one run.
    Dangling,
    /// Neither endpoint touches anything: a free-standing short line, not an end cap.
    Isolated,
}

fn parse_nonneg_f64(opts: &Map<String, Value>, key: &str) -> Result<Option<f64>, CadError> {
    let Some(val) = opts.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(v) = val.as_f64().filter(|x| x.is_finite() && *x >= 0.0) else {
        return Err(CadError::invalid_args(format!(
            "segmentRelations: '{key}' must be a finite non-negative number"
        )));
    };
    Ok(Some(v))
}

fn parse_parallel_gap(opts: &Map<String, Value>) -> Result<Option<[f64; 2]>, CadError> {
    let Some(val) = opts.get("parallel_gap") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(arr) = val.as_array().filter(|a| a.len() == 2) else {
        return Err(CadError::invalid_args(
            "segmentRelations: 'parallel_gap' must be [min_gap, max_gap]",
        ));
    };
    let (Some(lo), Some(hi)) = (arr[0].as_f64(), arr[1].as_f64()) else {
        return Err(CadError::invalid_args(
            "segmentRelations: 'parallel_gap' entries must be numeric",
        ));
    };
    if !lo.is_finite() || !hi.is_finite() || lo < 0.0 || hi < lo {
        return Err(CadError::invalid_args(
            "segmentRelations: 'parallel_gap' requires 0 <= min_gap <= max_gap",
        ));
    }
    Ok(Some([lo, hi]))
}

fn parse_cfg(
    opts: Option<&Map<String, Value>>,
    scene: &NormalizedScene,
) -> Result<RelationsCfg, CadError> {
    let empty_map = Map::new();
    let o = opts.unwrap_or(&empty_map);
    let diag = scene_bbox(scene)
        .map(|b| (b[2] - b[0]).hypot(b[3] - b[1]))
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or(1000.0);
    let default_tol = (diag * 1e-6).clamp(1e-4, 0.25);

    let target_layers: HashSet<String> =
        parse_string_list(o.get("layer").or_else(|| o.get("layers")))
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
    let against_layers: HashSet<String> =
        parse_string_list(o.get("against_layer").or_else(|| o.get("against_layers")))
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
    // One normalized window for lines and arcs alike, whatever corner order the caller used.
    let bbox = parse_bbox_opt(o.get("bbox"))
        .map_err(CadError::invalid_args)?
        .map(ClipWindow::from_bbox);
    let parallel_gap = parse_parallel_gap(o)?;
    let max_cap_len = parse_nonneg_f64(o, "max_cap_len")?.unwrap_or(0.0);
    let collinear_tol = parse_nonneg_f64(o, "collinear_tol")?
        .filter(|&v| v > 0.0)
        .unwrap_or(default_tol);
    let angle_deg = parse_nonneg_f64(o, "angle_tol_deg")?.unwrap_or(2.0).clamp(0.01, 45.0);
    let against_max_gap = parse_nonneg_f64(o, "against_max_gap")?
        .unwrap_or_else(|| parallel_gap.map_or(collinear_tol, |g| g[1]));
    let same_layer_only = o
        .get("same_layer_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(RelationsCfg {
        target_layers,
        against_layers,
        bbox,
        parallel_gap,
        max_cap_len,
        collinear_tol,
        cos_tol: angle_deg.to_radians().cos(),
        against_max_gap,
        same_layer_only,
    })
}

/// Analysis window of `opts.bbox` with an explicit owner for every edge (`#1110`).
///
/// The window is half-open, `[xmin, xmax) x [ymin, ymax)`: a segment lying on the seam shared
/// by two adjacent zones belongs to the zone on its max side only, the same ownership rule as
/// histogram bins and the top-left fill rule of rasterisers. Without it a seam-parallel line
/// passes the closed test of both zones and its whole length is counted twice, breaking the
/// per-zone additivity of `#880`. The far extent of the measured geometry is the one seam with
/// no zone after it, so it is owned by the zone that ends there (`close_far_edges`): that max
/// edge is closed and a min edge starting at it is open. A partition covering the drawing thus
/// counts its outermost lines exactly once, and a zone laid past the drawing never reclaims
/// them.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ClipWindow {
    lo: [f64; 2],
    hi: [f64; 2],
    /// Per axis (x, y): `true` when the max edge reaches the far extent and is closed.
    closed_hi: [bool; 2],
    /// Per axis (x, y): `true` when the min edge starts at (or past) the far extent and is
    /// open, leaving lines there to the zone that ends at it.
    open_lo: [bool; 2],
}

impl ClipWindow {
    fn from_bbox(bbox: [f64; 4]) -> Self {
        Self {
            lo: [bbox[0].min(bbox[2]), bbox[1].min(bbox[3])],
            hi: [bbox[0].max(bbox[2]), bbox[1].max(bbox[3])],
            closed_hi: [false, false],
            open_lo: [false, false],
        }
    }

    /// The closed rectangle `[xmin, ymin, xmax, ymax]` at which curves are cut.
    fn rect(&self) -> [f64; 4] {
        [self.lo[0], self.lo[1], self.hi[0], self.hi[1]]
    }

    /// Half-open ownership of a point already inside the closed `rect`: a point on an open
    /// edge belongs to the neighbouring zone. Curve pieces are cut exactly at the window edges
    /// and classified by an interior point, so the test is exact: the open test of one zone is
    /// the exact complement of the closed test of its neighbour, and a curve piece lying on a
    /// shared seam (a conic collapsed onto it by a degenerate placement) has exactly one owner.
    fn owns_point(&self, p: [f64; 2]) -> bool {
        (0..2).all(|k| {
            let above_lo = p[k] > self.lo[k] || (!self.open_lo[k] && p[k] >= self.lo[k]);
            let below_hi = p[k] < self.hi[k] || (self.closed_hi[k] && p[k] <= self.hi[k]);
            above_lo && below_hi
        })
    }
}

/// Coordinate tie band: values closer than this at the magnitude `scale` are the same
/// coordinate. It keeps the historical absolute `1e-9` near the origin and grows with the
/// magnitude (about 4500 ulp) so survey coordinates far from the origin, where `1e-9` is
/// below one ulp, still absorb rounding noise. Ownership stays exact whatever the band:
/// the open and closed tests of a shared seam are complementary.
fn coord_tie_eps(scale: f64) -> f64 {
    (scale.abs() * 1e-12).max(1e-9)
}

/// Resolves edge ownership at the far extent of the measured target geometry, its straight
/// `segs` and its unclipped native `arcs` alike: a max edge reaching it is closed, a min edge
/// starting at it is open. Called once per query before clipping, never per span, so every
/// line, arc and reference span is judged against the same ownership, and every zone query on
/// the same layers sees the same far extent.
fn close_far_edges(cfg: &mut RelationsCfg, segs: &[FlatSegment], arcs: &[curve::SourceArc]) {
    let Some(win) = cfg.bbox.as_mut() else {
        return;
    };
    let boxes = segs
        .iter()
        .map(|s| [s.x1.min(s.x2), s.y1.min(s.y2), s.x1.max(s.x2), s.y1.max(s.y2)])
        .chain(curve::source_bounds(arcs));
    let (near, far) = boxes.fold(
        ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]),
        |(n, f), b| ([n[0].min(b[0]), n[1].min(b[1])], [f[0].max(b[2]), f[1].max(b[3])]),
    );
    let at_far = |v: f64, k: usize| {
        far[k].is_finite() && v >= far[k] - coord_tie_eps(v.abs().max(far[k].abs()))
    };
    // On an axis where all geometry shares one coordinate there is nothing to partition, so a
    // window starting on it keeps its closed min edge instead of dropping everything.
    let spans = |k: usize| far[k] - near[k] > coord_tie_eps(far[k].abs().max(near[k].abs()));
    let (lo, hi) = (win.lo, win.hi);
    win.closed_hi = std::array::from_fn(|k| at_far(hi[k], k));
    win.open_lo = std::array::from_fn(|k| spans(k) && at_far(lo[k], k));
}

fn clip_segment_bbox(
    a: [f64; 2],
    b: [f64; 2],
    win: &ClipWindow,
) -> Option<([f64; 2], [f64; 2])> {
    let [xmin, ymin] = win.lo;
    let [xmax, ymax] = win.hi;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let parallel_eps = 1e-12 * dx.abs().max(dy.abs()).max(1.0);
    // (p, q, half-open, edge, coordinate): a min edge is owned unless it starts at the far
    // extent; a max edge is owned only when it reaches the far extent.
    let checks = [
        (-dx, a[0] - xmin, win.open_lo[0], xmin, a[0]),
        (dx, xmax - a[0], !win.closed_hi[0], xmax, a[0]),
        (-dy, a[1] - ymin, win.open_lo[1], ymin, a[1]),
        (dy, ymax - a[1], !win.closed_hi[1], ymax, a[1]),
    ];
    for (p, q, half_open, edge, coord) in checks {
        if p.abs() <= parallel_eps {
            // Parallel to this edge: a segment inside the tie band of an open edge lies on the
            // seam and belongs to the neighbouring zone. The band depends only on the seam and
            // the segment, never on the rest of the window, so the open test of one zone and
            // the closed test of its neighbour are exact complements (`q_max = c - x`,
            // `q_min = x - c`) and each seam line has exactly one owner.
            let eps = coord_tie_eps(edge.abs().max(coord.abs()));
            let inside = if half_open { q > eps } else { q >= -eps };
            if !inside {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
            if t0 > t1 {
                return None;
            }
        }
    }
    let ca = [a[0] + t0 * dx, a[1] + t0 * dy];
    let cb = [a[0] + t1 * dx, a[1] + t1 * dy];
    ((cb[0] - ca[0]).hypot(cb[1] - ca[1]) > 1e-12).then_some((ca, cb))
}

fn is_clipped(len: f64, src_len: f64) -> bool {
    len < src_len - 1e-9 * src_len.max(1.0)
}

fn make_seg_vec(s: &FlatSegment, bbox: Option<&ClipWindow>) -> Option<SegVec> {
    let src_len = (s.x2 - s.x1).hypot(s.y2 - s.y1);
    if src_len <= 1e-12 || !src_len.is_finite() {
        return None;
    }
    let (a, b) = match bbox {
        Some(bb) => clip_segment_bbox([s.x1, s.y1], [s.x2, s.y2], bb)?,
        None => ([s.x1, s.y1], [s.x2, s.y2]),
    };
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len <= 1e-12 || !len.is_finite() {
        return None;
    }
    // Relative tolerance: Liang-Barsky reproduces an uncut segment exactly (t0 = 0, t1 = 1),
    // so any shortfall beyond rounding means the window really trimmed it.
    let clipped = is_clipped(len, src_len);
    let len = if clipped { len } else { src_len };
    let (ux_raw, uy_raw) = (dx / len, dy / len);
    // Canonical orientation: `a -> b` always points along +x (or +y when vertical), so the
    // drawing direction of an entity never changes any downstream result.
    let flip = ux_raw < -1e-12 || (ux_raw.abs() <= 1e-12 && uy_raw < 0.0);
    let (a, b, ux, uy) = if flip { (b, a, -ux_raw, -uy_raw) } else { (a, b, ux_raw, uy_raw) };
    Some(SegVec {
        layer: s.layer.clone(),
        layer_low: s.layer.to_ascii_lowercase(),
        a,
        b,
        ux,
        uy,
        len,
        src_len,
        clipped,
    })
}

fn point_segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len2 = dx * dx + dy * dy;
    let t = if len2 <= 1e-24 {
        0.0
    } else {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
    };
    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
}

fn build_rtree(segs: &[SegVec], pad: f64) -> RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> {
    let items: Vec<_> = segs
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let x0 = s.a[0].min(s.b[0]) - pad;
            let y0 = s.a[1].min(s.b[1]) - pad;
            let x1 = s.a[0].max(s.b[0]) + pad;
            let y1 = s.a[1].max(s.b[1]) + pad;
            GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), idx)
        })
        .collect();
    RTree::bulk_load(items)
}

fn merge_intervals(mut ivs: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    if ivs.is_empty() {
        return ivs;
    }
    ivs.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut out = Vec::with_capacity(ivs.len());
    let mut cur = ivs[0];
    for (s, e) in ivs.into_iter().skip(1) {
        if s <= cur.1 {
            cur.1 = cur.1.max(e);
        } else {
            out.push(cur);
            cur = (s, e);
        }
    }
    out.push(cur);
    out
}

fn sum_intervals(ivs: Vec<(f64, f64)>) -> f64 {
    merge_intervals(ivs)
        .into_iter()
        .map(|(s, e)| (e - s).max(0.0))
        .sum()
}

fn project_to_line(p: [f64; 2], origin: [f64; 2], ux: f64, uy: f64) -> (f64, f64) {
    let dx = p[0] - origin[0];
    let dy = p[1] - origin[1];
    let along = dx * ux + dy * uy;
    let perp = (-dx * uy + dy * ux).abs();
    (along, perp)
}

/// Total, input-order-independent ranking used by collinear deduplication and every
/// length accumulation: same layer first, longer segments first, then lexicographic
/// canonical endpoints (`make_seg_vec` already orients `a -> b` canonically), finally the
/// original-case layer name. Two segments that compare `Equal` are geometrically identical,
/// so whichever of them is visited first cannot change any output value.
fn canonical_cmp(x: &SegVec, y: &SegVec) -> std::cmp::Ordering {
    x.layer_low
        .cmp(&y.layer_low)
        .then_with(|| y.len.total_cmp(&x.len))
        .then_with(|| x.a[0].total_cmp(&y.a[0]))
        .then_with(|| x.a[1].total_cmp(&y.a[1]))
        .then_with(|| x.b[0].total_cmp(&y.b[0]))
        .then_with(|| x.b[1].total_cmp(&y.b[1]))
        .then_with(|| x.layer.cmp(&y.layer))
}

/// Parameter interval (along `s`, measured from `s.a`) of the part of piece `s_iv` of `s`
/// that lies within `collinear_tol` of piece `k_iv` of `k` **inside their actual overlap**.
///
/// The test is geometrically symmetric in `(s, k)`: both pieces are expressed in the frame of
/// their common angle bisector `m` (normal `n`), the overlap is the intersection of their
/// axial extents on `m`, and the separation is `|y_s(x) - y_k(x)|` along `n` (only inside
/// the `angle_tol_deg` cone). Because the separation is linear in `x`, the within-tolerance
/// part is a single closed sub-interval.
/// Nothing outside the overlap is ever reported, so a gap between two collinear pieces is
/// never treated as covered (no implicit gap bridging).
fn covered_within_tol(
    s: &SegVec,
    s_iv: (f64, f64),
    k: &SegVec,
    k_iv: (f64, f64),
    cfg: &RelationsCfg,
) -> Option<(f64, f64)> {
    let tol = cfg.collinear_tol;
    let dot = s.ux * k.ux + s.uy * k.uy;
    if dot.abs() < cfg.cos_tol {
        return None;
    }
    let sign = if dot >= 0.0 { 1.0 } else { -1.0 };
    let (kx, ky) = (sign * k.ux, sign * k.uy);
    let (mx_raw, my_raw) = (s.ux + kx, s.uy + ky);
    let mlen = mx_raw.hypot(my_raw);
    if mlen <= 1e-12 {
        return None;
    }
    let (mx, my) = (mx_raw / mlen, my_raw / mlen);
    let (nx, ny) = (-my, mx);
    let o = s.a;
    let frame = |p: [f64; 2]| {
        let dx = p[0] - o[0];
        let dy = p[1] - o[1];
        (dx * mx + dy * my, dx * nx + dy * ny)
    };
    let at = |seg: &SegVec, t: f64| [seg.a[0] + t * seg.ux, seg.a[1] + t * seg.uy];

    // `dot(s.u, m) = cos(theta / 2) > 0`, so axial order follows the parameter on `s`.
    let (xs0, ys0) = frame(at(s, s_iv.0));
    let (xs1, ys1) = frame(at(s, s_iv.1));
    let (mut xk0, mut yk0) = frame(at(k, k_iv.0));
    let (mut xk1, mut yk1) = frame(at(k, k_iv.1));
    if xk0 > xk1 {
        std::mem::swap(&mut xk0, &mut xk1);
        std::mem::swap(&mut yk0, &mut yk1);
    }
    let (sdx, kdx) = (xs1 - xs0, xk1 - xk0);
    if sdx <= 1e-12 || kdx <= 1e-12 {
        return None;
    }
    let xl = xs0.max(xk0);
    let xr = xs1.min(xk1);
    if xr - xl <= 1e-12 {
        return None;
    }
    let ys = |x: f64| ys0 + (x - xs0) * (ys1 - ys0) / sdx;
    let yk = |x: f64| yk0 + (x - xk0) * (yk1 - yk0) / kdx;
    let dl = ys(xl) - yk(xl);
    let dr = ys(xr) - yk(xr);
    let (u0, u1) = if (dr - dl).abs() <= f64::EPSILON * (1.0 + dl.abs() + dr.abs()) {
        if dl.abs().max(dr.abs()) > tol {
            return None;
        }
        (0.0, 1.0)
    } else {
        let r0 = (-tol - dl) / (dr - dl);
        let r1 = (tol - dl) / (dr - dl);
        (r0.min(r1).max(0.0), r0.max(r1).min(1.0))
    };
    if u1 <= u0 {
        return None;
    }
    let x_lo = xl + u0 * (xr - xl);
    let x_hi = xl + u1 * (xr - xl);
    let span = s_iv.1 - s_iv.0;
    let t_lo = (s_iv.0 + (x_lo - xs0) / sdx * span).clamp(s_iv.0, s_iv.1);
    let t_hi = (s_iv.0 + (x_hi - xs0) / sdx * span).clamp(s_iv.0, s_iv.1);
    (t_hi - t_lo > 1e-12).then_some((t_lo, t_hi))
}

/// `[0, len]` minus the (already merged, sorted) covered intervals.
fn subtract_intervals(len: f64, covered: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut cursor = 0.0_f64;
    for &(s, e) in covered {
        if s > cursor {
            out.push((cursor, s.min(len)));
        }
        cursor = cursor.max(e);
        if cursor >= len {
            break;
        }
    }
    if cursor < len {
        out.push((cursor, len));
    }
    out
}

/// Same-layer collinear deduplication (`collinear_tol`, `angle_tol_deg`).
///
/// Greedy representative cover in the canonical order of `canonical_cmp` (`main` must already
/// be sorted by it): every segment keeps only the parts of itself that are **not** within
/// `collinear_tol` of a part already kept by an earlier segment, measured on the actual
/// overlap by the symmetric test of `covered_within_tol`. Guarantees:
/// - the output is a function of the segment set only (input order and endpoint direction do
///   not matter);
/// - every removed point lies within `collinear_tol` of a *kept* representative, so the error
///   is bounded for the whole group and never chains transitively across near-parallel runs;
/// - each kept piece is a sub-piece of an original segment, so gaps are never filled and
///   `unique_len <= main_len` always holds.
fn deduplicate_collinear(main: &[SegVec], cfg: &RelationsCfg) -> Vec<SegVec> {
    if main.is_empty() {
        return Vec::new();
    }
    let tol = cfg.collinear_tol;
    let tree = build_rtree(main, tol);
    let mut kept: Vec<Vec<(f64, f64)>> = vec![Vec::new(); main.len()];
    let mut unique = Vec::with_capacity(main.len());
    for (i, s) in main.iter().enumerate() {
        let env = AABB::from_corners(
            [s.a[0].min(s.b[0]) - tol, s.a[1].min(s.b[1]) - tol],
            [s.a[0].max(s.b[0]) + tol, s.a[1].max(s.b[1]) + tol],
        );
        let mut covered = Vec::new();
        for entry in tree.locate_in_envelope_intersecting(env) {
            let j = entry.data;
            if j >= i || main[j].layer_low != s.layer_low {
                continue;
            }
            for &piece in &kept[j] {
                let full = (0.0, s.len);
                if let Some(iv) = covered_within_tol(s, full, &main[j], piece, cfg) {
                    covered.push(iv);
                }
            }
        }
        let pieces: Vec<(f64, f64)> = subtract_intervals(s.len, &merge_intervals(covered))
            .into_iter()
            .filter(|&(t0, t1)| t1 - t0 > 1e-9)
            .collect();
        for &(t0, t1) in &pieces {
            unique.push(SegVec {
                layer: s.layer.clone(),
                layer_low: s.layer_low.clone(),
                a: [s.a[0] + t0 * s.ux, s.a[1] + t0 * s.uy],
                b: [s.a[0] + t1 * s.ux, s.a[1] + t1 * s.uy],
                ux: s.ux,
                uy: s.uy,
                len: t1 - t0,
                src_len: s.src_len,
                clipped: s.clipped,
            });
        }
        kept[i] = pieces;
    }
    unique
}

/// Signed perpendicular offset of `p` from the support line through `origin` with unit
/// direction `(ux, uy)`, measured along the left normal `(-uy, ux)`.
fn signed_offset(p: [f64; 2], origin: [f64; 2], ux: f64, uy: f64) -> f64 {
    -(p[0] - origin[0]) * uy + (p[1] - origin[1]) * ux
}

/// Shortest along-axis length credited as a real overlap or band match; shorter spans are
/// single-point contacts produced by floating-point rounding.
const MIN_MATCH_LEN: f64 = 1e-9;
/// Relative slope below which an offset function is treated as constant (exactly parallel).
const FLAT_SLOPE_REL: f64 = 1e-12;

/// Sub-interval of `span = [t0, t1]` on which the affine offset `s(t)` (with
/// `offsets = [s(t0), s(t1)]`) stays inside the closed `band = [lo, hi]`. Touching the band at
/// a single point is not a match.
fn affine_band_interval(span: [f64; 2], offsets: [f64; 2], band: [f64; 2]) -> Option<(f64, f64)> {
    let ([t0, t1], [s0, s1], [lo, hi]) = (span, offsets, band);
    let ds = s1 - s0;
    let scale = s0.abs().max(s1.abs()).max(1.0);
    let (a, b) = if ds.abs() <= FLAT_SLOPE_REL * scale {
        let s = 0.5 * (s0 + s1);
        if !(lo..=hi).contains(&s) {
            return None;
        }
        (t0, t1)
    } else {
        let dt = t1 - t0;
        let ta = t0 + (lo - s0) / ds * dt;
        let tb = t0 + (hi - s0) / ds * dt;
        (t0.max(ta.min(tb)), t1.min(ta.max(tb)))
    };
    (b - a > MIN_MATCH_LEN).then_some((a, b))
}

/// Portions of `u` (as `[start, end]` offsets from `u`'s lower end along `u`) whose
/// perpendicular distance to the near-parallel segment `v` lies within `[min_gap, max_gap]`.
///
/// The distance is evaluated pointwise inside the actual projected overlap of the two
/// segments: `v`'s signed offset from `u`'s support line is affine in the along-axis
/// parameter, so the matching set is the intersection of that affine function with the
/// two-sided band `min_gap <= |s| <= max_gap` (at most two intervals, e.g. when `v` crosses
/// `u` with a non-zero `min_gap`). Distances at `v`'s endpoints outside the overlap never
/// influence the result.
fn interval_overlap_with_band(
    u: &SegVec,
    v: &SegVec,
    min_gap: f64,
    max_gap: f64,
    cos_tol: f64,
) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    if (u.ux * v.ux + u.uy * v.uy).abs() < cos_tol {
        return out;
    }
    let (u0, _) = project_to_line(u.a, u.a, u.ux, u.uy);
    let (u1, _) = project_to_line(u.b, u.a, u.ux, u.uy);
    let (ulo, uhi) = (u0.min(u1), u0.max(u1));
    let (tv0, _) = project_to_line(v.a, u.a, u.ux, u.uy);
    let (tv1, _) = project_to_line(v.b, u.a, u.ux, u.uy);
    let dtv = tv1 - tv0;
    if dtv.abs() <= MIN_MATCH_LEN {
        return out;
    }
    let o0 = ulo.max(tv0.min(tv1));
    let o1 = uhi.min(tv0.max(tv1));
    if o1 - o0 <= MIN_MATCH_LEN {
        return out;
    }
    let sv0 = signed_offset(v.a, u.a, u.ux, u.uy);
    let sv1 = signed_offset(v.b, u.a, u.ux, u.uy);
    let offset_at = |t: f64| sv0 + (sv1 - sv0) * ((t - tv0) / dtv);
    let (s_lo, s_hi) = (offset_at(o0), offset_at(o1));
    for band in [[min_gap, max_gap], [-max_gap, -min_gap]] {
        if let Some((a, b)) = affine_band_interval([o0, o1], [s_lo, s_hi], band) {
            out.push((a - ulo, b - ulo));
        }
    }
    out
}

/// Spans of one side of the analysis: straight pieces and native arc pieces.
#[derive(Clone, Copy)]
struct Spans<'a> {
    lines: &'a [SegVec],
    arcs: &'a [curve::ArcSpan],
}

/// Pairing (`parallel_gap`) and cross-layer matching (`against_layers`) of every unique span,
/// straight or curved, against every partner span of either kind.
fn evaluate_relations(
    unique: Spans<'_>,
    against: Spans<'_>,
    cfg: &RelationsCfg,
    by_layer: &mut BTreeMap<String, LayerAccum>,
) {
    let par_pad = cfg.parallel_gap.map_or(0.0, |g| g[1]);
    let (line_tree, arc_tree) = (build_rtree(unique.lines, par_pad), curve::build_tree(unique.arcs, par_pad));
    let pairs = curve::Partners { lines: unique.lines, line_tree: &line_tree, arcs: unique.arcs, arc_tree: &arc_tree };
    let gap = cfg.against_max_gap;
    let (ref_tree, ref_arc_tree) = (build_rtree(against.lines, gap), curve::build_tree(against.arcs, gap));
    let refs = curve::Partners { lines: against.lines, line_tree: &ref_tree, arcs: against.arcs, arc_tree: &ref_arc_tree };
    let has_against = !against.lines.is_empty() || !against.arcs.is_empty();

    let spans = unique.lines.iter().enumerate().map(|(i, l)| (curve::Prim::Line(l), Some(i), None));
    let spans = spans.chain(unique.arcs.iter().enumerate().map(|(i, a)| (curve::Prim::Arc(a), None, Some(i))));
    for (u, skip_line, skip_arc) in spans {
        let acc = by_layer.entry(u.layer().to_owned()).or_default();
        acc.unique_count += 1;
        acc.unique_len += u.len();
        if u.is_affine() {
            acc.affine_arc_len += u.len();
            continue;
        }
        if let Some(band) = cfg.parallel_gap {
            let q = curve::Query {
                band,
                cos_tol: cfg.cos_tol,
                layer: cfg.same_layer_only.then_some(u.layer_low()),
                skip_line,
                skip_arc,
            };
            acc.paired_face_len += curve::related_len(u, &pairs, q);
        }
        if has_against {
            let q = curve::Query {
                band: [0.0, gap],
                cos_tol: cfg.cos_tol,
                layer: None,
                skip_line: None,
                skip_arc: None,
            };
            acc.against_matched_len += curve::related_len(u, &refs, q);
        }
    }
}

fn format_layer_json(acc: &LayerAccum) -> Value {
    let dup = (acc.main_len - acc.unique_len).max(0.0);
    let unpaired = (acc.unique_len - acc.paired_face_len).max(0.0);
    let paired_centerline = 0.5 * acc.paired_face_len;
    let unmatched = (acc.unique_len - acc.against_matched_len).max(0.0);
    json!({
        "raw_count": acc.raw_count,
        "raw_len": acc.raw_len,
        "short_cap_count": acc.short_cap_count,
        "short_cap_len": acc.short_cap_len,
        "short_cap_bridged_count": acc.short_cap_bridged_count,
        "short_cap_bridged_len": acc.short_cap_bridged_len,
        "short_cap_dangling_count": acc.short_cap_dangling_count,
        "short_cap_dangling_len": acc.short_cap_dangling_len,
        "short_cap_isolated_count": acc.short_cap_isolated_count,
        "short_cap_isolated_len": acc.short_cap_isolated_len,
        "clipped_count": acc.clipped_count,
        "clipped_len": acc.clipped_len,
        "clipped_src_len": acc.clipped_src_len,
        "clip_short_count": acc.clip_short_count,
        "clip_short_len": acc.clip_short_len,
        "main_count": acc.main_count,
        "main_len": acc.main_len,
        "unique_count": acc.unique_count,
        "unique_len": acc.unique_len,
        "collinear_dup_len": dup,
        "paired_face_len": acc.paired_face_len,
        "paired_centerline_approx_len": paired_centerline,
        "unpaired_len": unpaired,
        "against_matched_len": acc.against_matched_len,
        "against_unmatched_len": unmatched,
        "affine_arc_len": acc.affine_arc_len,
    })
}

/// Classifies how many endpoints of each short-cap candidate touch a transverse segment of
/// the same layer. Judged on the **unclipped** source geometry so a `bbox` edge never invents
/// or removes a connection; parallel neighbours (duplicates, collinear continuations) do not
/// count, because a closing cap joins strands across their direction. Native arcs are
/// strands too, tested at the exact foot point with their local tangent.
fn classify_cap_topology(
    segs: &[FlatSegment],
    candidates: &[native::Cap],
    strands: &curve::Strands<'_>,
    cfg: &RelationsCfg,
) -> Vec<CapTopology> {
    let tol = cfg.collinear_tol;
    let full: Vec<Option<SegVec>> = segs.iter().map(|fs| make_seg_vec(fs, None)).collect();
    let items: Vec<_> = full
        .iter()
        .enumerate()
        .filter_map(|(idx, sv)| {
            let s = sv.as_ref()?;
            Some(GeomWithData::new(
                Rectangle::from_corners(
                    [s.a[0].min(s.b[0]) - tol, s.a[1].min(s.b[1]) - tol],
                    [s.a[0].max(s.b[0]) + tol, s.a[1].max(s.b[1]) + tol],
                ),
                idx,
            ))
        })
        .collect();
    let tree = RTree::bulk_load(items);
    candidates
        .iter()
        .map(|cap| {
            let touches = |end: &native::End| {
                let p = end.point;
                let [ux, uy] = end.direction;
                if ux == 0. && uy == 0. {
                    return false;
                }
                let env = AABB::from_corners([p[0] - tol, p[1] - tol], [p[0] + tol, p[1] + tol]);
                tree.locate_in_envelope_intersecting(env).any(|entry| {
                    let j = entry.data;
                    let Some(other) = full[j].as_ref().filter(|_| Some(j) != cap.line_index) else {
                        return false;
                    };
                    other.layer.eq_ignore_ascii_case(&cap.layer)
                        && (ux * other.ux + uy * other.uy).abs() < cfg.cos_tol
                        && point_segment_distance(p, other.a, other.b) <= tol
                })
                    || strands.touches(p, [ux, uy], &cap.layer, cap.arc_index, cfg.cos_tol)
            };
            match (touches(&cap.ends[0]), touches(&cap.ends[1])) {
                (true, true) => CapTopology::Bridged,
                (false, false) => CapTopology::Isolated,
                _ => CapTopology::Dangling,
            }
        })
        .collect()
}

/// Splits segments into short-cap candidates and main segments.
///
/// The cap test uses the segment's native length (`src_len`), never the length left inside the
/// `bbox`: clipping is a choice of analysis window, not a property of the drawing, so it must
/// not change a segment's class. Otherwise one long line measured zone by zone loses every
/// boundary piece shorter than `max_cap_len` (`#880`). Cut pieces that end up short stay in
/// `main`/`unique` and are additionally reported as `clip_short_*`.
fn collect_seg_vecs(
    segs: &[FlatSegment],
    cfg: &RelationsCfg,
    by_layer: Option<&mut BTreeMap<String, LayerAccum>>,
    arcs: &curve::Collected,
) -> Vec<SegVec> {
    let mut caps: Vec<native::Cap> = Vec::new();
    // Preserve original indices for topology queries while accumulating in canonical order.
    let mut all: Vec<_> = segs
        .iter()
        .enumerate()
        .filter_map(|(idx, fs)| make_seg_vec(fs, cfg.bbox.as_ref()).map(|sv| (idx, sv)))
        .collect();
    all.sort_by(|(_, x), (_, y)| canonical_cmp(x, y).then_with(|| x.src_len.total_cmp(&y.src_len)));
    let mut main_segs = Vec::with_capacity(all.len());
    let mut acc_map = by_layer;
    for (idx, sv) in all {
        let is_cap = sv.src_len <= cfg.max_cap_len;
        if let Some(map) = acc_map.as_deref_mut() {
            map.entry(sv.layer.clone()).or_default()
                .record_span(sv.src_len, sv.len, sv.clipped, cfg.max_cap_len);
        }
        if is_cap {
            if acc_map.is_some() {
                caps.push(native::Cap::line(idx, &segs[idx], &sv));
            }
        } else {
            main_segs.push(sv);
        }
    }
    if let Some(map) = acc_map {
        // Arc caps follow line caps; each cap is judged on its own, so order is irrelevant.
        caps.extend(arcs.caps.iter().cloned());
        if !caps.is_empty() {
            let strands = curve::Strands::new(&arcs.strands, cfg.collinear_tol);
            let roles = classify_cap_topology(segs, &caps, &strands, cfg);
            for (sv, role) in caps.iter().zip(roles) {
                let acc = map.entry(sv.layer.clone()).or_default();
                match role {
                    CapTopology::Bridged => {
                        acc.short_cap_bridged_count += 1;
                        acc.short_cap_bridged_len += sv.len;
                    }
                    CapTopology::Dangling => {
                        acc.short_cap_dangling_count += 1;
                        acc.short_cap_dangling_len += sv.len;
                    }
                    CapTopology::Isolated => {
                        acc.short_cap_isolated_count += 1;
                        acc.short_cap_isolated_len += sv.len;
                    }
                }
            }
        }
    }
    main_segs
}

fn summarize_spans(
    main: Spans<'_>,
    against: Spans<'_>,
    cfg: &RelationsCfg,
    mut by_layer: BTreeMap<String, LayerAccum>,
) -> Value {
    let unique = deduplicate_collinear(main.lines, cfg);
    let unique_tree = build_rtree(&unique, cfg.collinear_tol);
    let unique_arcs = curve::deduplicate(main.arcs, &unique, &unique_tree, cfg);
    let unique_spans = Spans { lines: &unique, arcs: &unique_arcs };
    evaluate_relations(unique_spans, against, cfg, &mut by_layer);

    let mut total = LayerAccum::default();
    let mut layer_rows = Map::new();
    for (name, acc) in &by_layer {
        total.add(acc);
        layer_rows.insert(name.clone(), format_layer_json(acc));
    }

    let mut out = match format_layer_json(&total) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    out.insert("parallel_gap_applied".into(), json!(cfg.parallel_gap));
    out.insert("max_cap_len".into(), json!(cfg.max_cap_len));
    out.insert("collinear_tol".into(), json!(cfg.collinear_tol));
    out.insert("against_max_gap".into(), json!(cfg.against_max_gap));
    out.insert("by_layer".into(), Value::Object(layer_rows));
    Value::Object(out)
}

/// Straight-only summary used by the unit tests of the line rules.
#[cfg(test)]
fn summarize_relations_output(
    main_segs: &[SegVec],
    against_segs: &[SegVec],
    cfg: &RelationsCfg,
    by_layer: BTreeMap<String, LayerAccum>,
) -> Value {
    let main = Spans { lines: main_segs, arcs: &[] };
    let against = Spans { lines: against_segs, arcs: &[] };
    summarize_spans(main, against, cfg, by_layer)
}

/// Entry point for `DrawingDoc.segmentRelations(opts?)`.
pub(super) fn eval_segment_relations(
    scene: &NormalizedScene,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, CadError> {
    let mut cfg = parse_cfg(opts, scene)?;
    let mut target_src = Vec::new();
    let target_flat = native::extract(scene, &cfg.target_layers, |layer, part| {
        target_src.push(curve::SourceArc { layer: layer.to_owned(), part });
    });
    // Edge ownership is resolved once from the whole target geometry, straight and curved,
    // before any line, arc or reference span is clipped.
    close_far_edges(&mut cfg, &target_flat, &target_src);
    let mut against_src = Vec::new();
    let against_flat = if cfg.against_layers.is_empty() {
        Vec::new()
    } else {
        native::extract(scene, &cfg.against_layers, |layer, part| {
            against_src.push(curve::SourceArc { layer: layer.to_owned(), part });
        })
    };
    let mut by_layer = BTreeMap::new();
    let target_arcs = curve::collect(&target_src, &cfg, Some(&mut by_layer));
    let against_arcs = curve::collect(&against_src, &cfg, None);
    let main_segs = collect_seg_vecs(&target_flat, &cfg, Some(&mut by_layer), &target_arcs);
    let against_segs = collect_seg_vecs(&against_flat, &cfg, None, &against_arcs);
    Ok(summarize_spans(
        Spans { lines: &main_segs, arcs: &target_arcs.main },
        Spans { lines: &against_segs, arcs: &against_arcs.main },
        &cfg,
        by_layer,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    mod arcs;
    mod native;

    fn mock_flat(handle: u64, layer: &str, a: [f64; 2], b: [f64; 2]) -> FlatSegment {
        FlatSegment {
            handle: format!("{handle:X}"),
            layer: layer.to_owned(),
            x1: a[0],
            y1: a[1],
            x2: b[0],
            y2: b[1],
            length: (b[0] - a[0]).hypot(b[1] - a[1]),
        }
    }

    #[test]
    fn separates_collinear_dups_caps_parallel_pairs_and_cross_layer_overlap() {
        let target_flat = vec![
            // Double-line band along y=0 and y=200 (len=4000), plus exact duplicate of top face
            mock_flat(1, "BAND", [0.0, 0.0], [4000.0, 0.0]),
            mock_flat(2, "BAND", [0.0, 200.0], [4000.0, 200.0]),
            mock_flat(3, "BAND", [0.0, 200.0], [4000.0, 200.0]),
            // Two short end caps <= 250
            mock_flat(4, "BAND", [0.0, 0.0], [0.0, 200.0]),
            mock_flat(5, "BAND", [4000.0, 0.0], [4000.0, 200.0]),
            // Single unpaired line (len=1500)
            mock_flat(6, "BAND", [0.0, 1000.0], [1500.0, 1000.0]),
        ];
        // Reference layer matching 2500 of the double-line band at y=-10
        let against_flat = vec![mock_flat(7, "REF", [0.0, -10.0], [2500.0, -10.0])];
        let cfg = RelationsCfg {
            target_layers: HashSet::from(["band".to_owned()]),
            against_layers: HashSet::from(["ref".to_owned()]),
            bbox: None,
            parallel_gap: Some([40.0, 350.0]),
            max_cap_len: 250.0,
            collinear_tol: 1e-2,
            cos_tol: 2.0_f64.to_radians().cos(),
            against_max_gap: 250.0,
            same_layer_only: false,
        };
        let mut by_layer = BTreeMap::new();
        let main = collect_seg_vecs(&target_flat, &cfg, Some(&mut by_layer), &Default::default());
        let against = collect_seg_vecs(&against_flat, &cfg, None, &Default::default());
        let res = summarize_relations_output(&main, &against, &cfg, by_layer);
        assert!((res["raw_len"].as_f64().unwrap() - 13_900.0).abs() < 1e-6);
        assert!((res["short_cap_len"].as_f64().unwrap() - 400.0).abs() < 1e-6);
        assert!((res["collinear_dup_len"].as_f64().unwrap() - 4_000.0).abs() < 1e-6);
        assert!((res["unique_len"].as_f64().unwrap() - 9_500.0).abs() < 1e-6);
        assert!((res["paired_face_len"].as_f64().unwrap() - 8_000.0).abs() < 1e-6);
        assert!((res["paired_centerline_approx_len"].as_f64().unwrap() - 4_000.0).abs() < 1e-6);
        assert!((res["unpaired_len"].as_f64().unwrap() - 1_500.0).abs() < 1e-6);
        // REF covers [0..2500] on both faces (y=0 gap=10, y=200 gap=210) -> 5000 on BAND faces
        assert!((res["against_matched_len"].as_f64().unwrap() - 5_000.0).abs() < 1e-6);
        // Both caps close the y=0 and y=200 faces: genuine end caps, none isolated or dangling.
        assert!((res["short_cap_bridged_len"].as_f64().unwrap() - 400.0).abs() < 1e-6);
        assert_eq!(res["short_cap_bridged_count"].as_u64(), Some(2));
        assert_eq!(res["short_cap_dangling_count"].as_u64(), Some(0));
        assert_eq!(res["short_cap_isolated_count"].as_u64(), Some(0));
        assert_eq!(res["clipped_count"].as_u64(), Some(0));
    }

    fn cfg_with(bbox: Option<[f64; 4]>, max_cap_len: f64) -> RelationsCfg {
        RelationsCfg {
            target_layers: HashSet::new(),
            against_layers: HashSet::new(),
            bbox: bbox.map(ClipWindow::from_bbox),
            parallel_gap: None,
            max_cap_len,
            collinear_tol: 1e-3,
            cos_tol: 2.0_f64.to_radians().cos(),
            against_max_gap: 1e-3,
            same_layer_only: false,
        }
    }

    /// Mirrors `eval_segment_relations`: edge ownership is resolved from the target set first.
    fn relations(target: &[FlatSegment], against: &[FlatSegment], cfg: &RelationsCfg) -> Value {
        let mut cfg = cfg.clone();
        close_far_edges(&mut cfg, target, &[]);
        let mut by_layer = BTreeMap::new();
        let main = collect_seg_vecs(target, &cfg, Some(&mut by_layer), &Default::default());
        let against = collect_seg_vecs(against, &cfg, None, &Default::default());
        summarize_relations_output(&main, &against, &cfg, by_layer)
    }

    fn f(v: &Value, key: &str) -> f64 {
        v[key].as_f64().unwrap_or_else(|| panic!("missing {key} in {v}"))
    }

    fn approx(v: &Value, key: &str, want: f64) {
        let got = f(v, key);
        assert!((got - want).abs() < 1e-6, "{key}: got {got}, want {want} in {v}");
    }

    /// #880 repro: one 1000-long line seen through an 80-wide window must stay a main run.
    #[test]
    fn bbox_clipped_long_line_is_not_a_short_cap() {
        let line = [mock_flat(1, "0", [0.0, 0.0], [1000.0, 0.0])];
        let res = relations(&line, &[], &cfg_with(Some([0.0, -1.0, 80.0, 1.0]), 100.0));
        approx(&res, "raw_len", 80.0);
        approx(&res, "short_cap_len", 0.0);
        assert_eq!(res["short_cap_count"].as_u64(), Some(0));
        approx(&res, "main_len", 80.0);
        approx(&res, "unique_len", 80.0);
        // The cut is still visible and independently countable.
        assert_eq!(res["clipped_count"].as_u64(), Some(1));
        approx(&res, "clipped_len", 80.0);
        approx(&res, "clipped_src_len", 1000.0);
        assert_eq!(res["clip_short_count"].as_u64(), Some(1));
        approx(&res, "clip_short_len", 80.0);
        approx(&res["by_layer"]["0"], "unique_len", 80.0);
    }

    /// Zone-by-zone takeoff must add up to the whole-drawing takeoff (measure additivity).
    #[test]
    fn partitioned_lengths_add_up_to_the_whole() {
        let line = [mock_flat(1, "0", [0.0, 0.0], [1000.0, 0.0])];
        let whole = relations(&line, &[], &cfg_with(None, 100.0));
        approx(&whole, "unique_len", 1000.0);
        assert_eq!(whole["clipped_count"].as_u64(), Some(0));
        approx(&whole, "clip_short_len", 0.0);
        let zones = [[0.0, -1.0, 80.0, 1.0], [80.0, -1.0, 950.0, 1.0], [950.0, -1.0, 1000.0, 1.0]];
        let mut sum = 0.0;
        let mut clip_short = 0.0;
        for z in zones {
            let r = relations(&line, &[], &cfg_with(Some(z), 100.0));
            approx(&r, "short_cap_len", 0.0);
            sum += f(&r, "unique_len");
            clip_short += f(&r, "clip_short_len");
        }
        assert!((sum - 1000.0).abs() < 1e-6, "zones sum {sum}");
        // 80 + 50 are boundary stubs; the 870 middle piece is long and not a stub.
        assert!((clip_short - 130.0).abs() < 1e-6, "clip_short {clip_short}");
    }

    /// Sums `key` over `zones` with the same options as `cfg`.
    fn zone_sum(
        target: &[FlatSegment],
        against: &[FlatSegment],
        cfg: &RelationsCfg,
        zones: &[[f64; 4]],
        key: &str,
    ) -> f64 {
        zones
            .iter()
            .map(|z| {
                let mut c = cfg.clone();
                c.bbox = Some(ClipWindow::from_bbox(*z));
                f(&relations(target, against, &c), key)
            })
            .sum()
    }

    /// Additivity up to coordinate rounding: `mag` is the largest coordinate magnitude.
    fn assert_additive(sum: f64, whole: f64, mag: f64, label: &str) {
        let tol = 1e-10 * mag.max(1.0) + 1e-9 * whole.abs().max(1.0);
        assert!((sum - whole).abs() <= tol, "{label}: zones {sum} vs whole {whole} (tol {tol})");
    }

    /// #1110 repro: an axis line lying on the seam x = 6000 is owned by the zone on its max
    /// side only, so the two zones add up to the whole instead of counting it twice.
    #[test]
    fn issue_1110_seam_parallel_line_is_owned_by_exactly_one_zone() {
        let segs = [
            mock_flat(1, "AXIS", [0.0, 0.0], [12000.0, 0.0]),
            mock_flat(2, "AXIS", [6000.0, 0.0], [6000.0, 8000.0]),
        ];
        let whole = relations(&segs, &[], &cfg_with(None, 0.0));
        approx(&whole, "unique_len", 20000.0);
        approx(&whole, "raw_len", 20000.0);
        let a = relations(&segs, &[], &cfg_with(Some([0.0, -1.0, 6000.0, 8000.0]), 0.0));
        let b = relations(&segs, &[], &cfg_with(Some([6000.0, -1.0, 12000.0, 8000.0]), 0.0));
        approx(&a, "raw_len", 6000.0);
        approx(&a, "unique_len", 6000.0);
        assert_eq!(a["raw_count"].as_u64(), Some(1), "{a}");
        approx(&b, "raw_len", 14000.0);
        approx(&b, "unique_len", 14000.0);
        assert_eq!(b["raw_count"].as_u64(), Some(2), "{b}");
        approx(&a["by_layer"]["AXIS"], "unique_len", 6000.0);
        approx(&b["by_layer"]["AXIS"], "unique_len", 14000.0);
    }

    /// One window on its own: the min edge is owned, an interior max edge is not, and a max
    /// edge reaching (or passing) the far extent of the geometry is closed.
    #[test]
    fn window_edge_ownership_min_closed_interior_max_open_far_max_closed() {
        let segs = [
            mock_flat(1, "0", [0.0, 0.0], [0.0, 100.0]), // on the min edge x = 0
            mock_flat(2, "0", [50.0, 0.0], [50.0, 100.0]), // on x = 50
            mock_flat(3, "0", [80.0, 0.0], [80.0, 100.0]), // far extent x = 80
        ];
        let run = |z: [f64; 4]| relations(&segs, &[], &cfg_with(Some(z), 0.0));
        // Interior max edge x = 50 is open: the x = 50 line belongs to the next zone.
        let r = run([0.0, 0.0, 50.0, 100.0]);
        approx(&r, "raw_len", 100.0);
        assert_eq!(r["raw_count"].as_u64(), Some(1), "{r}");
        // Min edge x = 50 owned, far max edge x = 80 closed.
        let r = run([50.0, 0.0, 80.0, 100.0]);
        approx(&r, "raw_len", 200.0);
        // A window past the far extent keeps the far line as before.
        let r = run([50.0, 0.0, 1e9, 100.0]);
        approx(&r, "raw_len", 200.0);
        // Far max edge reached only within rounding noise still closes.
        let r = run([50.0, 0.0, 80.0 - 1e-12, 100.0]);
        approx(&r, "raw_len", 200.0);
        // A window short of the far extent by more than the tie band leaves it out.
        let r = run([50.0, 0.0, 79.0, 100.0]);
        approx(&r, "raw_len", 100.0);
        // Same rule on the y axis: y = 100 is the far top edge of the vertical lines.
        let flat = [
            mock_flat(4, "0", [0.0, 0.0], [10.0, 0.0]),
            mock_flat(5, "0", [0.0, 40.0], [10.0, 40.0]),
            mock_flat(6, "0", [0.0, 100.0], [10.0, 100.0]),
        ];
        let run_y = |z: [f64; 4]| relations(&flat, &[], &cfg_with(Some(z), 0.0));
        approx(&run_y([0.0, 0.0, 10.0, 40.0]), "raw_len", 10.0);
        approx(&run_y([0.0, 40.0, 10.0, 100.0]), "raw_len", 20.0);
        // A swapped bbox describes the same window.
        approx(&run_y([10.0, 100.0, 0.0, 40.0]), "raw_len", 20.0);
    }

    /// A 2 x 2 grid with lines on both seams, on every border, a seam duplicate, a diagonal
    /// through the seam crossing and an interior line, adds up to the whole at tiny, unit and
    /// huge scales and far from the origin; nested sub-zones add up to their parent zone.
    #[test]
    fn grid_partition_with_seam_and_border_lines_is_additive_at_every_scale() {
        for (scale, offset) in [(1e-6, 0.0), (1.0, 0.0), (1e6, 0.0), (1.0, 1e8), (1e3, -5e7)] {
            let p = |x: f64, y: f64| [offset + x * scale, offset + y * scale];
            let ln = |h, a: [f64; 2], b: [f64; 2]| mock_flat(h, "G", p(a[0], a[1]), p(b[0], b[1]));
            let segs = [
                ln(1, [0.0, 0.0], [12.0, 0.0]),
                ln(2, [0.0, 8.0], [12.0, 8.0]),
                ln(3, [0.0, 0.0], [0.0, 8.0]),
                ln(4, [12.0, 8.0], [12.0, 0.0]),
                ln(5, [6.0, 0.0], [6.0, 8.0]),
                ln(6, [12.0, 4.0], [0.0, 4.0]),
                ln(7, [6.0, 8.0], [6.0, 0.0]),
                ln(8, [1.0, 1.0], [11.0, 7.0]),
                ln(9, [9.0, 2.0], [9.0, 6.0]),
            ];
            let zb = |x0: f64, y0: f64, x1: f64, y1: f64| {
                let (a, b) = (p(x0, y0), p(x1, y1));
                [a[0], a[1], b[0], b[1]]
            };
            let mut cfg = cfg_with(None, 0.0);
            // Dedup tolerance follows the drawing scale so distinct grid lines never merge.
            cfg.collinear_tol = 1e-4 * scale;
            let whole = relations(&segs, &[], &cfg);
            let mag = offset.abs() + 12.0 * scale;
            let want_unique = (40.0 + 20.0 + 10.0_f64.hypot(6.0) + 4.0) * scale;
            assert_additive(f(&whole, "unique_len"), want_unique, mag, "whole unique");
            let quads = [
                zb(0.0, 0.0, 6.0, 4.0),
                zb(6.0, 0.0, 12.0, 4.0),
                zb(0.0, 4.0, 6.0, 8.0),
                zb(6.0, 4.0, 12.0, 8.0),
            ];
            for key in ["raw_len", "main_len", "unique_len"] {
                let sum = zone_sum(&segs, &[], &cfg, &quads, key);
                assert_additive(sum, f(&whole, key), mag, &format!("{key} @ {scale}/{offset}"));
            }
            // Nested: the lower-right zone split at x = 9, where line 9 lies on the sub-seam.
            let parent = zone_sum(&segs, &[], &cfg, &quads[1..2], "unique_len");
            let subs = [zb(6.0, 0.0, 9.0, 4.0), zb(9.0, 0.0, 12.0, 4.0)];
            let nested = zone_sum(&segs, &[], &cfg, &subs, "unique_len");
            assert_additive(nested, parent, mag, &format!("nested @ {scale}/{offset}"));
            // [6, 9) x [0, 4): bottom border 3 + seam x = 6 once (4); the y = 4 seam and the
            // x = 9 line sit on its open max edges, the diagonal only touches the corner (6, 4).
            assert_additive(
                zone_sum(&segs, &[], &cfg, &subs[..1], "unique_len"),
                7.0 * scale,
                mag,
                &format!("sub-zone ownership @ {scale}/{offset}"),
            );
        }
    }

    /// Lines just off a seam, inside and outside the tie band, keep exactly one owner; the
    /// in-band line joins the max-side zone like a line exactly on the seam.
    #[test]
    fn near_seam_lines_have_one_owner_inside_and_outside_the_tie_band() {
        let cases = [(0.0, false), (5e-10, false), (-5e-10, false), (1e-6, false), (-1e-6, true)];
        for (dx, left_owns) in cases {
            let segs = [
                mock_flat(1, "0", [6000.0 + dx, 0.0], [6000.0 + dx, 8000.0]),
                mock_flat(2, "0", [0.0, 0.0], [12000.0, 0.0]),
            ];
            let a = relations(&segs, &[], &cfg_with(Some([0.0, -1.0, 6000.0, 8000.0]), 0.0));
            let b = relations(&segs, &[], &cfg_with(Some([6000.0, -1.0, 12000.0, 8000.0]), 0.0));
            let whole = relations(&segs, &[], &cfg_with(None, 0.0));
            let (ua, ub) = (f(&a, "unique_len"), f(&b, "unique_len"));
            assert!((ua + ub - f(&whole, "unique_len")).abs() < 1e-6, "dx {dx}: {ua} + {ub}");
            assert_eq!(ua > 6000.0 + 1.0, left_owns, "dx {dx}: left zone {ua}");
            assert_eq!(ub > 6000.0 + 1.0, !left_owns, "dx {dx}: right zone {ub}");
        }
    }

    /// A reference line on the same seam follows the same owner as the target line, so the
    /// cross-layer matched length adds up across zones as well.
    #[test]
    fn seam_reference_line_matches_in_the_owning_zone_only() {
        let target = [
            mock_flat(1, "T", [6000.0, 0.0], [6000.0, 8000.0]),
            mock_flat(2, "T", [0.0, 0.0], [12000.0, 0.0]),
        ];
        let against = [mock_flat(3, "R", [6000.0, 0.0], [6000.0, 8000.0])];
        let mut cfg = cfg_with(None, 0.0);
        cfg.against_max_gap = 1.0;
        let whole = relations(&target, &against, &cfg);
        approx(&whole, "against_matched_len", 8000.0);
        let zones = [[0.0, -1.0, 6000.0, 8000.0], [6000.0, -1.0, 12000.0, 8000.0]];
        let mut a_cfg = cfg.clone();
        a_cfg.bbox = Some(ClipWindow::from_bbox(zones[0]));
        let a = relations(&target, &against, &a_cfg);
        approx(&a, "unique_len", 6000.0);
        approx(&a, "against_matched_len", 0.0);
        let matched = zone_sum(&target, &against, &cfg, &zones, "against_matched_len");
        assert!((matched - 8000.0).abs() < 1e-6, "matched {matched}");
        let unique = zone_sum(&target, &against, &cfg, &zones, "unique_len");
        assert!((unique - 20000.0).abs() < 1e-6, "unique {unique}");
    }

    /// When the far extent of the drawing is itself a seam, the zone ending there owns the
    /// border line and a zone laid past the drawing does not reclaim it, on both axes.
    #[test]
    fn zone_past_the_far_extent_does_not_reclaim_the_far_border_line() {
        let segs = [
            mock_flat(1, "0", [0.0, 0.0], [6000.0, 0.0]),
            mock_flat(2, "0", [6000.0, 0.0], [6000.0, 8000.0]),
            mock_flat(3, "0", [0.0, 8000.0], [6000.0, 8000.0]),
        ];
        let cfg = cfg_with(None, 0.0);
        let whole = relations(&segs, &[], &cfg);
        approx(&whole, "unique_len", 20000.0);
        let run = |z: [f64; 4]| relations(&segs, &[], &cfg_with(Some(z), 0.0));
        approx(&run([0.0, -1.0, 6000.0, 8000.0]), "unique_len", 20000.0);
        let past_x = run([6000.0, -1.0, 12000.0, 8000.0]);
        approx(&past_x, "unique_len", 0.0);
        assert_eq!(past_x["raw_count"].as_u64(), Some(0), "{past_x}");
        let past_y = run([0.0, 8000.0, 6000.0, 9000.0]);
        approx(&past_y, "unique_len", 0.0);
        let zones = [[0.0, -1.0, 6000.0, 8000.0], [6000.0, -1.0, 12000.0, 8000.0]];
        assert_additive(zone_sum(&segs, &[], &cfg, &zones, "unique_len"), 20000.0, 12000.0, "x");
        let zones = [[0.0, -1.0, 6000.0, 4000.0], [0.0, 4000.0, 6000.0, 8000.0]];
        assert_additive(zone_sum(&segs, &[], &cfg, &zones, "unique_len"), 20000.0, 12000.0, "y");
        // Degenerate axis: every line lies on y = 0, so a window starting at y = 0 keeps them.
        let flat = [mock_flat(4, "0", [0.0, 0.0], [1000.0, 0.0])];
        let r = relations(&flat, &[], &cfg_with(Some([0.0, 0.0, 400.0, 10.0]), 0.0));
        approx(&r, "unique_len", 400.0);
        let r = relations(&flat, &[], &cfg_with(Some([400.0, 0.0, 1000.0, 0.0]), 0.0));
        approx(&r, "unique_len", 600.0);
    }

    /// A real closing cap stays a cap, keeps its bridged role, and stays a cap when the window
    /// cuts through it (role read from the unclipped drawing).
    #[test]
    fn genuine_short_cap_is_bridged_even_when_clipped() {
        let band = [
            mock_flat(1, "W", [0.0, 0.0], [1000.0, 0.0]),
            mock_flat(2, "W", [0.0, 50.0], [1000.0, 50.0]),
            mock_flat(3, "W", [0.0, 0.0], [0.0, 50.0]),
            mock_flat(4, "W", [1000.0, 0.0], [1000.0, 50.0]),
        ];
        let res = relations(&band, &[], &cfg_with(None, 100.0));
        approx(&res, "short_cap_len", 100.0);
        approx(&res, "short_cap_bridged_len", 100.0);
        assert_eq!(res["short_cap_bridged_count"].as_u64(), Some(2));
        approx(&res, "short_cap_isolated_len", 0.0);
        approx(&res, "unique_len", 2000.0);

        // Window keeps the left cap's lower half and 200 of the bottom face only.
        let res = relations(&band, &[], &cfg_with(Some([-1.0, -1.0, 200.0, 25.0]), 100.0));
        approx(&res, "short_cap_len", 25.0);
        approx(&res, "short_cap_bridged_len", 25.0);
        assert_eq!(res["clipped_count"].as_u64(), Some(2));
        approx(&res, "unique_len", 200.0);
        approx(&res, "clip_short_len", 0.0);
    }

    /// A free-standing short line is still a length candidate, but flagged isolated rather than
    /// passing as an end cap; a tick hanging off one run is dangling.
    #[test]
    fn isolated_and_dangling_short_lines_are_told_apart_from_caps() {
        let segs = [
            mock_flat(1, "W", [0.0, 0.0], [1000.0, 0.0]),
            mock_flat(2, "W", [500.0, 0.0], [500.0, 40.0]), // tick: one end on the run
            mock_flat(3, "W", [0.0, 500.0], [60.0, 500.0]), // free-standing short line
            mock_flat(4, "W", [0.0, 500.0], [60.0, 500.0]), // exact duplicate must not "bridge" it
            mock_flat(5, "X", [2000.0, -20.0], [2000.0, 20.0]), // other-layer line under the cap
            mock_flat(6, "W", [1990.0, 0.0], [2010.0, 0.0]), // short, crosses only layer X
        ];
        let res = relations(&segs, &[], &cfg_with(None, 100.0));
        approx(&res, "short_cap_len", 40.0 + 60.0 + 60.0 + 40.0 + 20.0);
        approx(&res, "short_cap_dangling_len", 40.0);
        assert_eq!(res["short_cap_dangling_count"].as_u64(), Some(1));
        approx(&res, "short_cap_isolated_len", 60.0 + 60.0 + 40.0 + 20.0);
        approx(&res, "short_cap_bridged_len", 0.0);
        approx(&res, "unique_len", 1000.0);
        approx(&res["by_layer"]["X"], "short_cap_isolated_len", 40.0);
    }

    /// Collinear continuations do not make a short piece a cap: only transverse strands count.
    #[test]
    fn collinear_neighbours_do_not_bridge_a_short_piece() {
        let segs = [
            mock_flat(1, "W", [0.0, 0.0], [500.0, 0.0]),
            mock_flat(2, "W", [500.0, 0.0], [550.0, 0.0]),
            mock_flat(3, "W", [550.0, 0.0], [1000.0, 0.0]),
        ];
        let res = relations(&segs, &[], &cfg_with(None, 100.0));
        approx(&res, "short_cap_len", 50.0);
        approx(&res, "short_cap_isolated_len", 50.0);
        approx(&res, "short_cap_bridged_len", 0.0);
    }

    /// Without a cap rule nothing is a cap and no stub is reported, clipped or not.
    #[test]
    fn zero_max_cap_len_disables_caps_and_stub_reporting() {
        let segs = [
            mock_flat(1, "W", [0.0, 0.0], [1000.0, 0.0]),
            mock_flat(2, "W", [0.0, 0.0], [0.0, 10.0]),
        ];
        let res = relations(&segs, &[], &cfg_with(Some([0.0, -1.0, 80.0, 20.0]), 0.0));
        assert_eq!(res["short_cap_count"].as_u64(), Some(0));
        assert_eq!(res["clip_short_count"].as_u64(), Some(0));
        assert_eq!(res["clipped_count"].as_u64(), Some(1));
        approx(&res, "main_len", 90.0);
    }

    /// Reference segments are classified by native length too: a long reference line cut by the
    /// window must still match the target run it lies against.
    #[test]
    fn clipped_against_reference_keeps_matching() {
        let target = [mock_flat(1, "T", [0.0, 0.0], [1000.0, 0.0])];
        let against = [mock_flat(2, "R", [0.0, -10.0], [1000.0, -10.0])];
        let mut cfg = cfg_with(Some([0.0, -20.0, 80.0, 5.0]), 100.0);
        cfg.against_max_gap = 20.0;
        let res = relations(&target, &against, &cfg);
        approx(&res, "unique_len", 80.0);
        approx(&res, "against_matched_len", 80.0);
        approx(&res, "against_unmatched_len", 0.0);
    }

    #[test]
    fn clipped_duplicate_matches_only_the_in_band_part() {
        let mut target = [
            mock_flat(1, "T", [0.0, 0.0], [1000.0, 0.0]),
            mock_flat(2, "T", [1000.0, 0.0], [0.0, 0.0]),
        ];
        let against = [mock_flat(3, "R", [0.0, 0.0], [1000.0, 10.0])];
        let mut cfg = cfg_with(Some([0.0, -1.0, 80.0, 1.0]), 100.0);
        cfg.against_max_gap = 0.4;
        for _ in 0..2 {
            let res = relations(&target, &against, &cfg);
            approx(&res, "short_cap_len", 0.0);
            approx(&res, "main_len", 160.0);
            approx(&res, "unique_len", 80.0);
            approx(&res, "against_matched_len", 40.0);
            target.reverse();
        }
    }

    /// Default-parameter run over a bare line set, mirroring `doc.segmentRelations({})`.
    fn run_default(lines: &[[f64; 4]]) -> Value {
        let flat: Vec<FlatSegment> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| mock_flat(i as u64 + 1, "0", [l[0], l[1]], [l[2], l[3]]))
            .collect();
        let (mut xmin, mut ymin, mut xmax, mut ymax) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for l in lines {
            xmin = xmin.min(l[0]).min(l[2]);
            ymin = ymin.min(l[1]).min(l[3]);
            xmax = xmax.max(l[0]).max(l[2]);
            ymax = ymax.max(l[1]).max(l[3]);
        }
        let diag = (xmax - xmin).hypot(ymax - ymin);
        let cfg = RelationsCfg {
            target_layers: HashSet::new(),
            against_layers: HashSet::new(),
            bbox: None,
            parallel_gap: None,
            max_cap_len: 0.0,
            collinear_tol: (diag * 1e-6).clamp(1e-4, 0.25),
            cos_tol: 2.0_f64.to_radians().cos(),
            against_max_gap: 0.0,
            same_layer_only: false,
        };
        let mut by_layer = BTreeMap::new();
        let main = collect_seg_vecs(&flat, &cfg, Some(&mut by_layer), &Default::default());
        summarize_relations_output(&main, &[], &cfg, by_layer)
    }

    fn lens(v: &Value) -> (f64, f64, f64) {
        (
            v["main_len"].as_f64().unwrap(),
            v["unique_len"].as_f64().unwrap(),
            v["collinear_dup_len"].as_f64().unwrap(),
        )
    }

    fn permutations(items: &[[f64; 4]]) -> Vec<Vec<[f64; 4]>> {
        if items.len() <= 1 {
            return vec![items.to_vec()];
        }
        let mut out = Vec::new();
        for i in 0..items.len() {
            let mut rest = items.to_vec();
            let head = rest.remove(i);
            for mut tail in permutations(&rest) {
                tail.insert(0, head);
                out.push(tail);
            }
        }
        out
    }

    fn reversed(l: [f64; 4]) -> [f64; 4] {
        [l[2], l[3], l[0], l[1]]
    }

    /// Every permutation and every endpoint reversal must give bit-identical metrics.
    fn assert_order_and_direction_invariant(lines: &[[f64; 4]]) -> Value {
        let base = run_default(lines);
        for perm in permutations(lines) {
            for mask in 0..(1u32 << perm.len()) {
                let variant: Vec<[f64; 4]> = perm
                    .iter()
                    .enumerate()
                    .map(|(k, &l)| if mask & (1 << k) != 0 { reversed(l) } else { l })
                    .collect();
                let got = run_default(&variant);
                assert_eq!(got, base, "variant {variant:?} diverged from {lines:?}");
            }
        }
        base
    }

    #[test]
    fn issue_873_short_near_collinear_overlap_is_order_independent() {
        // #873: [a, b] gave 1000 while [b, a] gave 1010.0000000125.
        let a = [0.0, 0.0, 1000.0, 0.0];
        let b = [0.0, 0.0, 10.0, 0.0005];
        let res = assert_order_and_direction_invariant(&[a, b]);
        let (main, unique, dup) = lens(&res);
        assert!((main - (1000.0 + 10.0_f64.hypot(0.0005))).abs() < 1e-9, "{res}");
        assert!((unique - 1000.0).abs() < 1e-9, "{res}");
        assert!((dup - 10.0_f64.hypot(0.0005)).abs() < 1e-9, "{res}");
        assert_eq!(res["unique_count"].as_u64(), Some(1), "{res}");
    }

    #[test]
    fn issue_873_sub_tolerance_gap_is_never_bridged() {
        // #873: the 0.0009 gap used to be filled, yielding unique 1000 > main 999.9991.
        let gap = [[0.0, 0.0, 500.0, 0.0], [500.0009, 0.0, 1000.0, 0.0]];
        let res = assert_order_and_direction_invariant(&gap);
        let (main, unique, dup) = lens(&res);
        assert!((main - 999.9991).abs() < 1e-9, "{res}");
        assert_eq!(unique, main, "no gap bridging: {res}");
        assert_eq!(dup, 0.0, "{res}");
        assert_eq!(res["unique_count"].as_u64(), Some(2), "{res}");

        // Control: exactly abutting collinear pieces are distinct, not duplicates.
        let abut = [[0.0, 0.0, 500.0, 0.0], [500.0, 0.0, 1000.0, 0.0]];
        let res = assert_order_and_direction_invariant(&abut);
        let (main, unique, dup) = lens(&res);
        assert_eq!((main, unique, dup), (1000.0, 1000.0, 0.0), "{res}");
    }

    #[test]
    fn issue_873_chained_near_parallel_runs_do_not_collapse_transitively() {
        // #873: five 1000-long runs 0.0009 apart (span 0.0036 > tol ~0.001) collapsed to 1000.
        let chain: Vec<[f64; 4]> =
            [0.0, 0.0009, 0.0018, 0.0027, 0.0036].iter().map(|&y| [0.0, y, 1000.0, y]).collect();
        let res = assert_order_and_direction_invariant(&chain);
        let tol = res["collinear_tol"].as_f64().unwrap();
        let (main, unique, _) = lens(&res);
        assert!((main - 5000.0).abs() < 1e-9, "{res}");
        // Greedy cover keeps y=0, y=0.0018, y=0.0036; each dropped run is within tol of a kept one.
        assert!((unique - 3000.0).abs() < 1e-9, "{res}");
        assert_eq!(res["unique_count"].as_u64(), Some(3), "{res}");
        assert!(0.0009 <= tol && 0.0018 > tol, "fixture assumes tol ~0.001, got {tol}");
        assert!(unique <= main, "{res}");
    }

    #[test]
    fn true_duplicates_and_partial_overlaps_are_removed_exactly_once() {
        // Exact duplicate (drawn backwards), partial overlap, and a contained piece.
        let lines = [
            [0.0, 0.0, 600.0, 0.0],
            [600.0, 0.0, 0.0, 0.0],
            [400.0, 0.0, 1000.0, 0.0],
            [100.0, 0.0, 200.0, 0.0],
        ];
        let res = assert_order_and_direction_invariant(&lines);
        let (main, unique, dup) = lens(&res);
        assert_eq!(main, 1900.0, "{res}");
        assert!((unique - 1000.0).abs() < 1e-9, "{res}");
        assert!((dup - 900.0).abs() < 1e-9, "{res}");
    }

    #[test]
    fn separated_parallels_slanted_and_crossing_lines_are_not_deduplicated() {
        // Negative controls: a parallel 0.01 away (10x tol), a line at 5 deg (> 2 deg), and a
        // perpendicular crossing must all survive untouched.
        let lines = [
            [0.0, 0.0, 1000.0, 0.0],
            [0.0, 0.01, 1000.0, 0.01],
            [0.0, 0.0, 1000.0 * 5f64.to_radians().cos(), 1000.0 * 5f64.to_radians().sin()],
            [500.0, -500.0, 500.0, 500.0],
        ];
        let res = assert_order_and_direction_invariant(&lines);
        let (main, unique, dup) = lens(&res);
        assert_eq!(unique, main, "{res}");
        assert_eq!(dup, 0.0, "{res}");
        assert_eq!(res["unique_count"].as_u64(), Some(4), "{res}");
    }

    #[test]
    fn symmetric_overlap_test_matches_in_both_directions() {
        let cfg = RelationsCfg {
            target_layers: HashSet::new(),
            against_layers: HashSet::new(),
            bbox: None,
            parallel_gap: None,
            max_cap_len: 0.0,
            collinear_tol: 1e-3,
            cos_tol: 2.0_f64.to_radians().cos(),
            against_max_gap: 0.0,
            same_layer_only: false,
        };
        let cover =
            |s: &SegVec, k: &SegVec| covered_within_tol(s, (0.0, s.len), k, (0.0, k.len), &cfg);
        let mk = |l: [f64; 4]| {
            make_seg_vec(&mock_flat(1, "L", [l[0], l[1]], [l[2], l[3]]), None).unwrap()
        };
        let long = mk([0.0, 0.0, 1000.0, 0.0]);
        let short = mk([0.0, 0.0, 10.0, 0.0005]);
        let a = cover(&short, &long).unwrap();
        let b = cover(&long, &short).unwrap();
        assert!(a.0.abs() < 1e-9 && (a.1 - short.len).abs() < 1e-9, "{a:?}");
        assert!(b.0.abs() < 1e-9 && (b.1 - 10.0).abs() < 1e-6, "{b:?}");
        // Diverging segment: only the part whose separation stays <= tol is covered.
        let fan = mk([0.0, 0.0, 100.0, 0.01]); // separation reaches tol at x = 10
        let c = cover(&fan, &long).unwrap();
        assert!(c.0.abs() < 1e-9 && (c.1 - 10.0).abs() < 1e-3, "{c:?}");
        // No overlap at all -> nothing covered, regardless of distance.
        let apart = mk([1000.0005, 0.0, 2000.0, 0.0]);
        assert!(cover(&apart, &long).is_none());
    }

    #[test]
    fn unique_len_never_exceeds_main_len_on_dense_noisy_fixture() {
        // Deterministic pseudo-random near-collinear clutter around three base lines.
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut lines = Vec::new();
        for base_y in [0.0, 300.0, 300.002] {
            for _ in 0..40 {
                let x0 = next() * 900.0;
                let x1 = x0 + 10.0 + next() * 400.0;
                let dy0 = (next() - 0.5) * 0.003;
                let dy1 = (next() - 0.5) * 0.003;
                lines.push([x0, base_y + dy0, x1, base_y + dy1]);
            }
        }
        let fwd = run_default(&lines);
        let mut rev = lines.clone();
        rev.reverse();
        let rev: Vec<[f64; 4]> = rev.into_iter().map(reversed).collect();
        assert_eq!(run_default(&rev), fwd);
        let (main, unique, dup) = lens(&fwd);
        assert!(unique <= main, "{fwd}");
        assert!((main - unique - dup).abs() < 1e-9, "{fwd}");
        assert!(unique > 0.0, "{fwd}");
    }

    fn seg(a: [f64; 2], b: [f64; 2]) -> SegVec {
        make_seg_vec(&mock_flat(0, "L", a, b), None).expect("non-degenerate test segment")
    }

    /// Length of `u` matched by `v` within `gap`, with the default 2 degree angle tolerance.
    fn band_len(u: &SegVec, v: &SegVec, gap: [f64; 2]) -> f64 {
        let cos_tol = 2.0_f64.to_radians().cos();
        sum_intervals(interval_overlap_with_band(u, v, gap[0], gap[1], cos_tol))
    }

    /// `against_matched_len` of MAIN (0,0)-(1000,0) against one REF line within `max_gap`.
    fn against_matched(reference: [f64; 4], max_gap: f64) -> f64 {
        let target_flat = vec![mock_flat(1, "MAIN", [0.0, 0.0], [1000.0, 0.0])];
        let against_flat = vec![mock_flat(
            2,
            "REF",
            [reference[0], reference[1]],
            [reference[2], reference[3]],
        )];
        let cfg = RelationsCfg {
            target_layers: HashSet::from(["main".to_owned()]),
            against_layers: HashSet::from(["ref".to_owned()]),
            bbox: None,
            parallel_gap: None,
            max_cap_len: 0.0,
            collinear_tol: 1e-3,
            cos_tol: 2.0_f64.to_radians().cos(),
            against_max_gap: max_gap,
            same_layer_only: false,
        };
        let mut by_layer = BTreeMap::new();
        let main = collect_seg_vecs(&target_flat, &cfg, Some(&mut by_layer), &Default::default());
        let against = collect_seg_vecs(&against_flat, &cfg, None, &Default::default());
        let res = summarize_relations_output(&main, &against, &cfg, by_layer);
        res["against_matched_len"].as_f64().expect("against_matched_len")
    }

    fn assert_close(got: f64, want: f64, label: &str) {
        assert!((got - want).abs() < 1e-6, "{label}: got {got}, want {want}");
    }

    #[test]
    fn against_match_uses_distance_inside_overlap_not_whole_partner_average() {
        // #875: partner extended far beyond the overlap stays within 1..11 over x in [0, 1000].
        assert_close(against_matched([0.0, 1.0, 1000.0, 11.0], 20.0), 1000.0, "same span");
        assert_close(against_matched([0.0, 1.0, 10000.0, 101.0], 20.0), 1000.0, "extended");
        // Distance falls from 35 to exactly 20 over the overlap: only an endpoint touches the band.
        assert_close(against_matched([0.0, 35.0, 2000.0, 5.0], 20.0), 0.0, "endpoint touch");
        assert_close(against_matched([0.0, 5.0, 1000.0, 5.0], 20.0), 1000.0, "parallel");
        // Reversed drawing direction of the reference must not change the result.
        assert_close(against_matched([10000.0, 101.0, 0.0, 1.0], 20.0), 1000.0, "reversed");
        assert_close(against_matched([2000.0, 5.0, 0.0, 35.0], 20.0), 0.0, "reversed touch");
        // Partner extending past both ends of MAIN only credits MAIN's own length.
        assert_close(against_matched([-5000.0, 3.0, 6000.0, 3.0], 20.0), 1000.0, "covering");
    }

    #[test]
    fn band_match_counts_partial_reverse_zero_crossing_and_min_gap() {
        let u = seg([0.0, 0.0], [1000.0, 0.0]);
        let u_rev = seg([1000.0, 0.0], [0.0, 0.0]);
        // Partial: offset rises 0 -> 30, within 20 for x in [0, 666.67].
        let rising = seg([0.0, 0.0], [1000.0, 30.0]);
        let rising_rev = seg([1000.0, 30.0], [0.0, 0.0]);
        assert_close(band_len(&u, &rising, [0.0, 20.0]), 2000.0 / 3.0, "partial");
        assert_close(band_len(&u_rev, &rising_rev, [0.0, 20.0]), 2000.0 / 3.0, "partial rev");
        // Crossing zero distance: offset -15 -> 15.
        let cross = seg([0.0, -15.0], [1000.0, 15.0]);
        let cross_rev = seg([1000.0, 15.0], [0.0, -15.0]);
        assert_close(band_len(&u, &cross, [0.0, 10.0]), 2000.0 / 3.0, "cross zero");
        // Non-zero min gap splits the crossing into [166.67, 333.33] and [666.67, 833.33].
        assert_close(band_len(&u, &cross, [5.0, 10.0]), 1000.0 / 3.0, "cross min gap");
        assert_close(band_len(&u_rev, &cross_rev, [5.0, 10.0]), 1000.0 / 3.0, "cross min rev");
        let cross_ivs = interval_overlap_with_band(&u, &cross, 5.0, 10.0, 0.99);
        assert_eq!(cross_ivs.len(), 2, "{cross_ivs:?}");
        // Non-zero min gap on exact parallels, on both sides of `u`.
        let parallel = |y: f64| seg([0.0, y], [1000.0, y]);
        assert_close(band_len(&u, &parallel(5.0), [10.0, 20.0]), 0.0, "too close");
        assert_close(band_len(&u, &parallel(15.0), [10.0, 20.0]), 1000.0, "above");
        assert_close(band_len(&u, &parallel(-15.0), [10.0, 20.0]), 1000.0, "below");
        // Controls: too far, no along-axis overlap, and beyond the angle tolerance.
        assert_close(band_len(&u, &parallel(25.0), [0.0, 20.0]), 0.0, "too far");
        let disjoint = seg([2000.0, 5.0], [3000.0, 5.0]);
        let angled = seg([0.0, 0.0], [1000.0, 60.0]);
        assert_close(band_len(&u, &disjoint, [0.0, 20.0]), 0.0, "disjoint");
        assert_close(band_len(&u, &angled, [0.0, 20.0]), 0.0, "angled");
    }
}
