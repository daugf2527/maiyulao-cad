//! Pure-Rust, scale-adaptive geometric dimension auditing:
//! 1. **Anchor Snap Audit (`dim_anchor_anomalies`)**: detects linear/aligned dimension
//!    definition points (`defpoint1` / `defpoint2`) that fail to snap onto any constraining
//!    geometric datum (vertex, endpoint, analytic circle/arc/ellipse extreme, or transverse
//!    curve edge) either directly or along the dimension's extension-line projection corridor.
//!    Crucially, segments parallel to the measurement axis `u` do NOT constrain position along
//!    `u`, catching anchors that slide inside a wall or float in empty space even when no text
//!    override exists.
//! 2. **Dimension Chain Closure Audit (`dim_chain_anomalies`)**: identifies collinear sub-dimension
//!    chains enclosed by a parallel overall/total dimension on the same axis and flags internal or
//!    boundary gaps (undimensioned spans), overlaps, and displayed-sum vs total mismatches.
//!
//! Pure-kernel invariants:
//! - Domain-agnostic and zero-lexicon (no CJK literals, no vendor tokens, no `domains::` imports).
//! - Scale-adaptive across micro-precision, millimeter, meter, and GIS coordinate regimes via
//!   `cad_kernel::ScaleContext`.
//! - Reuses `NormalizedScene::entity_rtree`, `crate::nearest_segment_point`, `crate::dist_pt_seg`,
//!   and analytic `ProjectedArc` / `PolyCurveSeg` geometry directly without building parallel
//!   spatial indices.

use crate::scene_ir::{NormalizedScene, PolyCurveSeg, SceneEntity};
use crate::transform::ProjectedArc;
use cad_kernel::{CadUnits, PhysicalMm, ScaleContext};
use rstar::AABB;
use serde::Serialize;
use std::collections::HashSet;
use std::f64::consts::{PI, TAU};

pub const MAX_DIM_ANCHOR_ANOMALIES: usize = 200;
pub const MAX_DIM_CHAIN_ANOMALIES: usize = 100;

/// A single mis-snapped or orphaned linear/aligned dimension definition point.
#[derive(Serialize, Clone, Debug)]
pub struct DimAnchorAnomaly {
    pub handle: String,
    pub layer: String,
    pub x: f64,
    pub y: f64,
    pub shown: String,
    pub measured_cad: f64,
    /// Which definition point failed snap validation: `"defpoint1"` or `"defpoint2"`.
    pub anchor_which: &'static str,
    pub anchor_point: [f64; 2],
    /// Signed offset along the dimension measurement axis `u` to the nearest constraining datum.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_drift_cad: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_drift_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nearest_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nearest_layer: Option<String>,
    /// `"anchor_snap_drift"` | `"anchor_orphaned"`
    pub kind: &'static str,
    /// `"high"` | `"medium"` | `"low"`
    pub severity: &'static str,
}

/// A gap or overlap interval along a broken dimension chain.
#[derive(Serialize, Clone, Debug)]
pub struct DimChainInterval {
    /// `"start_gap"` | `"internal_gap"` | `"end_gap"` | `"overlap"`
    pub kind: &'static str,
    pub start_xy: [f64; 2],
    pub end_xy: [f64; 2],
    pub span_cad: f64,
}

/// A parallel overall/sub-dimension chain whose segments fail to close cleanly.
#[derive(Serialize, Clone, Debug)]
pub struct DimChainAnomaly {
    pub total_handle: String,
    pub total_layer: String,
    pub x: f64,
    pub y: f64,
    pub total_shown: String,
    pub total_measured_cad: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_parsed: Option<f64>,
    pub sub_handles: Vec<String>,
    pub sub_shown: Vec<String>,
    pub sub_sum_measured_cad: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_sum_parsed: Option<f64>,
    pub geometric_diff_cad: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displayed_diff: Option<f64>,
    pub axis_deg: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub intervals: Vec<DimChainInterval>,
    /// `"chain_gap"` | `"chain_overlap"` | `"chain_sum_mismatch"`
    pub kind: &'static str,
    /// `"high"` | `"medium"`
    pub severity: &'static str,
}

/// Extracted linear/aligned dimension geometry in normalized layout coordinates.
#[derive(Clone, Debug)]
pub(crate) struct DimGeomRecord {
    pub handle: String,
    pub layer: String,
    pub text_xy: [f64; 2],
    pub defpoint1: [f64; 2],
    pub defpoint2: [f64; 2],
    pub dim_line_point: [f64; 2],
    /// Unit measurement direction vector in normalized layout coordinates.
    pub axis_u: [f64; 2],
    pub shown: String,
    pub measured_cad: f64,
    pub parsed_shown: Option<f64>,
}

#[derive(Default)]
pub(crate) struct DimGeomAuditResult {
    pub anchor_anomalies: Vec<DimAnchorAnomaly>,
    pub anchor_total: usize,
    pub anchor_truncated: bool,
    pub chain_anomalies: Vec<DimChainAnomaly>,
    pub chain_total: usize,
    pub chain_truncated: bool,
}

#[derive(Clone, Copy)]
struct DirectHit {
    euclid_dist: f64,
    delta_u: f64,
    ent_idx: usize,
}

#[derive(Clone, Copy)]
struct ExtHit {
    abs_du: f64,
    delta_u: f64,
    ext_offset: f64,
    ent_idx: usize,
}

struct DirectQuery {
    p: [f64; 2],
    u: [f64; 2],
    n: [f64; 2],
    search_r: f64,
    geom_eps: f64,
    min_len_sq: f64,
}

struct ExtQuery {
    p: [f64; 2],
    u: [f64; 2],
    n: [f64; 2],
    ext_dir: [f64; 2],
    t_min: f64,
    t_max: f64,
    margin_u_band: f64,
    geom_eps: f64,
    env_min: [f64; 2],
    env_max: [f64; 2],
}

#[inline]
fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn round_coord(v: f64) -> f64 {
    ScaleContext::round_sig12(v)
}

#[inline]
fn is_non_geom_entity_type(et: &str) -> bool {
    matches!(
        et,
        "DIMENSION"
            | "TEXT"
            | "MTEXT"
            | "HATCH"
            | "LEADER"
            | "MULTILEADER"
            | "WIPEOUT"
            | "VIEWPORT"
            | "IMAGE"
            | "ATTRIB"
            | "ATTDEF"
            | "ACAD_TABLE_CELL"
            | "ACAD_PROXY_TEXT"
    )
}

#[inline]
fn is_polygonal_entity_type(et: &str) -> bool {
    matches!(
        et,
        "LINE" | "LWPOLYLINE" | "POLYLINE2D" | "POLYLINE" | "SOLID" | "3DFACE"
    )
}

#[inline]
fn is_auditable_geom_entity(
    ent: &SceneEntity,
    active_space: &str,
    expanded_bbox: Option<[f64; 4]>,
) -> bool {
    if !ent.space.eq_ignore_ascii_case(active_space)
        || ent.occluded_by_wipeout
        || ent.nonplot_in_source
        || ent.layer.eq_ignore_ascii_case("Defpoints")
        || is_non_geom_entity_type(ent.etype.as_str())
    {
        return false;
    }
    if let Some(eb) = expanded_bbox {
        if ent.bbox[2] < eb[0]
            || ent.bbox[0] > eb[2]
            || ent.bbox[3] < eb[1]
            || ent.bbox[1] > eb[3]
        {
            return false;
        }
    }
    if ent.etype == "POINT" {
        return ent.bbox[0].is_finite()
            && ent.bbox[1].is_finite()
            && ent.bbox[2].is_finite()
            && ent.bbox[3].is_finite();
    }
    ent.projected_arc.is_some()
        || ent.curve_segments.as_deref().is_some_and(|s| !s.is_empty())
        || ent.points.len() >= 2
}

#[inline]
fn arc_contains_param(arc: &ProjectedArc, t: f64) -> bool {
    if arc.full() {
        return true;
    }
    let lo = arc.start + arc.sweep.min(0.0);
    let span = arc.sweep.abs();
    let dt = (t - lo).rem_euclid(TAU);
    dt <= span + 1e-9 || (TAU - dt) <= 1e-9
}

#[inline]
fn arc_tangent_dir(arc: &ProjectedArc, t: f64, geom_eps: f64) -> Option<[f64; 2]> {
    let (s, c) = t.sin_cos();
    let tx = -arc.u.0 * s + arc.v.0 * c;
    let ty = -arc.u.1 * s + arc.v.1 * c;
    let len = tx.hypot(ty);
    if !len.is_finite() || len <= geom_eps {
        return None;
    }
    Some([tx / len, ty / len])
}

/// Closest point on an analytic `ProjectedArc` to `p`, returning `(dist, foot, tangent_dir)`.
fn closest_point_on_arc(
    arc: &ProjectedArc,
    p: [f64; 2],
    geom_eps: f64,
) -> Option<(f64, [f64; 2], Option<[f64; 2]>)> {
    if !(arc.center.0.is_finite()
        && arc.center.1.is_finite()
        && arc.u.0.is_finite()
        && arc.u.1.is_finite()
        && arc.v.0.is_finite()
        && arc.v.1.is_finite())
    {
        return None;
    }
    let span = arc.sweep.abs();
    if !span.is_finite() || span <= 1e-12 {
        return None;
    }
    let full = arc.full();
    let lo = arc.start + arc.sweep.min(0.0);
    let hi = lo + span;
    let steps: usize = if full {
        32
    } else {
        ((span / TAU * 32.0).ceil() as usize).clamp(8, 32)
    };

    let eval_d2 = |t: f64| -> (f64, [f64; 2]) {
        let (x, y) = arc.point(t);
        let dx = x - p[0];
        let dy = y - p[1];
        (dx * dx + dy * dy, [x, y])
    };

    let mut best_t = lo;
    let (mut best_d2, mut best_pt) = eval_d2(lo);
    let end_i = if full { steps } else { steps + 1 };
    for i in 1..end_i {
        let t = lo + span * (i as f64) / (steps as f64);
        let (d2, pt) = eval_d2(t);
        if d2 < best_d2 {
            best_d2 = d2;
            best_t = t;
            best_pt = pt;
        }
    }

    // Safeguarded Newton refinement on f(t) = 0.5 * |P(t) - p|^2
    for _ in 0..5 {
        let (s, c) = best_t.sin_cos();
        let rx = best_pt[0] - p[0];
        let ry = best_pt[1] - p[1];
        let dpx = -arc.u.0 * s + arc.v.0 * c;
        let dpy = -arc.u.1 * s + arc.v.1 * c;
        let ddpx = -arc.u.0 * c - arc.v.0 * s;
        let ddpy = -arc.u.1 * c - arc.v.1 * s;
        let grad = rx * dpx + ry * dpy;
        let hess = dpx * dpx + dpy * dpy + rx * ddpx + ry * ddpy;
        let scale_sq = (dpx * dpx + dpy * dpy).max(geom_eps * geom_eps);
        if !grad.is_finite() || !hess.is_finite() || hess <= scale_sq * 1e-12 {
            break;
        }
        let step = (grad / hess).clamp(-0.5, 0.5);
        if step.abs() <= 1e-12 {
            break;
        }
        let cand_t = if full {
            best_t - step
        } else {
            (best_t - step).clamp(lo, hi)
        };
        let (cand_d2, cand_pt) = eval_d2(cand_t);
        if cand_d2 < best_d2 {
            best_d2 = cand_d2;
            best_t = cand_t;
            best_pt = cand_pt;
        } else {
            break;
        }
    }

    if !best_d2.is_finite() {
        return None;
    }
    let dir = arc_tangent_dir(arc, best_t, geom_eps);
    Some((best_d2.sqrt(), best_pt, dir))
}

/// Emit analytic datum points of a `ProjectedArc`: optional center, open endpoints, and exact
/// tangent/quadrant extremes along `u` and `n` for arbitrary dimension orientations.
fn visit_arc_datum_points(
    arc: &ProjectedArc,
    include_center: bool,
    u: [f64; 2],
    n: [f64; 2],
    geom_eps: f64,
    mut f: impl FnMut([f64; 2]),
) {
    if !(arc.center.0.is_finite()
        && arc.center.1.is_finite()
        && arc.u.0.is_finite()
        && arc.u.1.is_finite()
        && arc.v.0.is_finite()
        && arc.v.1.is_finite())
    {
        return;
    }
    if include_center {
        f([arc.center.0, arc.center.1]);
    }
    if !arc.full() {
        let p0 = arc.point(arc.start);
        let p1 = arc.point(arc.start + arc.sweep);
        if p0.0.is_finite() && p0.1.is_finite() {
            f([p0.0, p0.1]);
        }
        if p1.0.is_finite() && p1.1.is_finite() {
            f([p1.0, p1.1]);
        }
    }
    for axis in [u, n] {
        let a = arc.u.0 * axis[0] + arc.u.1 * axis[1];
        let b = arc.v.0 * axis[0] + arc.v.1 * axis[1];
        if a.hypot(b) <= geom_eps {
            continue;
        }
        let t_ext = b.atan2(a);
        for t in [t_ext, t_ext + PI] {
            if arc_contains_param(arc, t) {
                let pt = arc.point(t);
                if pt.0.is_finite() && pt.1.is_finite() {
                    f([pt.0, pt.1]);
                }
            }
        }
    }
}

/// Solve exact analytic intersections `du(t) == 0` between an extension ray and a `ProjectedArc`.
fn visit_arc_ext_crossings(arc: &ProjectedArc, q: &ExtQuery, mut f: impl FnMut(f64)) {
    let au = arc.u.0 * q.u[0] + arc.u.1 * q.u[1];
    let av = arc.v.0 * q.u[0] + arc.v.1 * q.u[1];
    let r_u = au.hypot(av);
    if !r_u.is_finite() || r_u <= q.geom_eps {
        return;
    }
    let c0 = (arc.center.0 - q.p[0]) * q.u[0] + (arc.center.1 - q.p[1]) * q.u[1];
    let ratio = -c0 / r_u;
    if !ratio.is_finite() || ratio.abs() > 1.0 {
        return;
    }
    let phase = av.atan2(au);
    let delta = ratio.clamp(-1.0, 1.0).acos();
    for t in [phase - delta, phase + delta] {
        if !arc_contains_param(arc, t) {
            continue;
        }
        let Some(dir) = arc_tangent_dir(arc, t, q.geom_eps) else {
            continue;
        };
        if (dir[0] * q.u[1] - dir[1] * q.u[0]).abs() < 0.25 {
            continue;
        }
        let pt = arc.point(t);
        if !(pt.0.is_finite() && pt.1.is_finite()) {
            continue;
        }
        let tn = (pt.0 - q.p[0]) * q.ext_dir[0] + (pt.1 - q.p[1]) * q.ext_dir[1];
        if tn >= q.t_min && tn <= q.t_max {
            f(tn);
        }
    }
}

/// Shortest Euclidean distance from `p` to any curve/segment of `ent` within `band`.
fn min_dist_to_entity(ent: &SceneEntity, p: [f64; 2], band: f64, geom_eps: f64) -> f64 {
    if ent.etype == "POINT" {
        return f64::INFINITY;
    }
    if let Some(arc) = ent.projected_arc.as_deref() {
        return closest_point_on_arc(arc, p, geom_eps)
            .map(|(d, _, _)| d)
            .unwrap_or(f64::INFINITY);
    }
    let mut best = f64::INFINITY;
    let check_seg = |a: [f64; 2], b: [f64; 2], best: &mut f64| {
        if !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()) {
            return;
        }
        if a[0].max(b[0]) < p[0] - band
            || a[0].min(b[0]) > p[0] + band
            || a[1].max(b[1]) < p[1] - band
            || a[1].min(b[1]) > p[1] + band
        {
            return;
        }
        if (b[0] - a[0]).hypot(b[1] - a[1]) <= geom_eps {
            return;
        }
        let d = crate::dist_pt_seg(p, a, b);
        if d < *best {
            *best = d;
        }
    };
    if let Some(segs) = ent.curve_segments.as_deref() {
        for &seg in segs {
            match seg {
                PolyCurveSeg::Line(a, b) | PolyCurveSeg::Shallow(_, [a, b]) => {
                    check_seg(a, b, &mut best);
                }
                PolyCurveSeg::Arc(arc) => {
                    if let Some((d, _, _)) = closest_point_on_arc(&arc, p, geom_eps) {
                        if d < best {
                            best = d;
                        }
                    }
                }
            }
        }
    } else if ent.points.len() >= 2 {
        let n_seg = if ent.closed {
            ent.points.len()
        } else {
            ent.points.len() - 1
        };
        for i in 0..n_seg {
            let a = ent.points[i];
            let b = ent.points[(i + 1) % ent.points.len()];
            check_seg(a, b, &mut best);
        }
    }
    best
}

#[inline]
fn consider_direct_hit(d: f64, du: f64, ent_idx: usize, search_r: f64, best: &mut Option<DirectHit>) {
    if d > search_r {
        return;
    }
    let better = match *best {
        None => true,
        Some(prev) => {
            d < prev.euclid_dist - 1e-12
                || ((d - prev.euclid_dist).abs() <= 1e-12 && ent_idx < prev.ent_idx)
        }
    };
    if better {
        *best = Some(DirectHit {
            euclid_dist: d,
            delta_u: du,
            ent_idx,
        });
    }
}

#[inline]
fn consider_direct_pt(
    pt: [f64; 2],
    ent_idx: usize,
    q: &DirectQuery,
    best: &mut Option<DirectHit>,
) {
    if !(pt[0].is_finite() && pt[1].is_finite()) {
        return;
    }
    let d = (pt[0] - q.p[0]).hypot(pt[1] - q.p[1]);
    if d <= q.search_r {
        let du = (pt[0] - q.p[0]) * q.u[0] + (pt[1] - q.p[1]) * q.u[1];
        consider_direct_hit(d, du, ent_idx, q.search_r, best);
    }
}

fn consider_direct_seg(
    a: [f64; 2],
    b: [f64; 2],
    ent_idx: usize,
    q: &DirectQuery,
    best: &mut Option<DirectHit>,
) {
    if !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()) {
        return;
    }
    if a[0].max(b[0]) < q.p[0] - q.search_r
        || a[0].min(b[0]) > q.p[0] + q.search_r
        || a[1].max(b[1]) < q.p[1] - q.search_r
        || a[1].min(b[1]) > q.p[1] + q.search_r
    {
        return;
    }
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len <= q.geom_eps {
        return;
    }
    let cross = ((dx * q.u[1] - dy * q.u[0]) / len).abs();
    if cross < 0.25 {
        return;
    }
    let foot = crate::nearest_segment_point(q.p, a, b, q.min_len_sq);
    let d = (q.p[0] - foot[0]).hypot(q.p[1] - foot[1]);
    if d <= q.search_r {
        let du = (foot[0] - q.p[0]) * q.u[0] + (foot[1] - q.p[1]) * q.u[1];
        consider_direct_hit(d, du, ent_idx, q.search_r, best);
    }
}

fn consider_direct_arc(
    arc: &ProjectedArc,
    include_center: bool,
    ent_idx: usize,
    q: &DirectQuery,
    best: &mut Option<DirectHit>,
) {
    visit_arc_datum_points(arc, include_center, q.u, q.n, q.geom_eps, |pt| {
        consider_direct_pt(pt, ent_idx, q, best);
    });
    if let Some((d, foot, Some(dir))) = closest_point_on_arc(arc, q.p, q.geom_eps) {
        if d <= q.search_r && (dir[0] * q.u[1] - dir[1] * q.u[0]).abs() >= 0.25 {
            let du = (foot[0] - q.p[0]) * q.u[0] + (foot[1] - q.p[1]) * q.u[1];
            consider_direct_hit(d, du, ent_idx, q.search_r, best);
        }
    }
}

fn eval_entity_direct(
    ent: &SceneEntity,
    ent_idx: usize,
    q: &DirectQuery,
    best: &mut Option<DirectHit>,
) {
    let et = ent.etype.as_str();
    if et == "POINT" {
        let b = ent.bbox;
        consider_direct_pt([0.5 * (b[0] + b[2]), 0.5 * (b[1] + b[3])], ent_idx, q, best);
        return;
    }
    if let Some(arc) = ent.projected_arc.as_deref() {
        consider_direct_arc(arc, true, ent_idx, q, best);
        return;
    }
    if let Some(segs) = ent.curve_segments.as_deref() {
        for &seg in segs {
            match seg {
                PolyCurveSeg::Line(a, b) => {
                    consider_direct_pt(a, ent_idx, q, best);
                    consider_direct_pt(b, ent_idx, q, best);
                    consider_direct_seg(a, b, ent_idx, q, best);
                }
                PolyCurveSeg::Shallow(arc, [a, b]) => {
                    consider_direct_pt(a, ent_idx, q, best);
                    consider_direct_pt(b, ent_idx, q, best);
                    visit_arc_datum_points(&arc, false, q.u, q.n, q.geom_eps, |pt| {
                        consider_direct_pt(pt, ent_idx, q, best);
                    });
                    consider_direct_seg(a, b, ent_idx, q, best);
                }
                PolyCurveSeg::Arc(arc) => {
                    consider_direct_arc(&arc, false, ent_idx, q, best);
                }
            }
        }
        return;
    }
    if ent.points.len() >= 2 {
        if is_polygonal_entity_type(et) {
            for &pt in &ent.points {
                consider_direct_pt(pt, ent_idx, q, best);
            }
        } else {
            if let Some(&first) = ent.points.first() {
                consider_direct_pt(first, ent_idx, q, best);
            }
            if let Some(&last) = ent.points.last() {
                consider_direct_pt(last, ent_idx, q, best);
            }
        }
        let n_seg = if ent.closed {
            ent.points.len()
        } else {
            ent.points.len() - 1
        };
        for i in 0..n_seg {
            let a = ent.points[i];
            let b = ent.points[(i + 1) % ent.points.len()];
            consider_direct_seg(a, b, ent_idx, q, best);
        }
    }
}

#[inline]
fn consider_ext_hit(du: f64, tn: f64, ent_idx: usize, best: &mut Option<ExtHit>) {
    let abs_du = du.abs();
    let better = match *best {
        None => true,
        Some(prev) => {
            abs_du < prev.abs_du - 1e-9
                || ((abs_du - prev.abs_du).abs() <= 1e-9
                    && (tn.abs() < prev.ext_offset.abs() - 1e-9
                        || ((tn.abs() - prev.ext_offset.abs()).abs() <= 1e-9
                            && ent_idx < prev.ent_idx)))
        }
    };
    if better {
        *best = Some(ExtHit {
            abs_du,
            delta_u: du,
            ext_offset: tn,
            ent_idx,
        });
    }
}

#[inline]
fn consider_ext_pt(pt: [f64; 2], ent_idx: usize, q: &ExtQuery, best: &mut Option<ExtHit>) {
    if !(pt[0].is_finite() && pt[1].is_finite()) {
        return;
    }
    let tn = (pt[0] - q.p[0]) * q.ext_dir[0] + (pt[1] - q.p[1]) * q.ext_dir[1];
    if tn < q.t_min || tn > q.t_max {
        return;
    }
    let du = (pt[0] - q.p[0]) * q.u[0] + (pt[1] - q.p[1]) * q.u[1];
    if du.abs() <= q.margin_u_band {
        consider_ext_hit(du, tn, ent_idx, best);
    }
}

fn consider_ext_seg(
    a: [f64; 2],
    b: [f64; 2],
    ent_idx: usize,
    q: &ExtQuery,
    best: &mut Option<ExtHit>,
) {
    if !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()) {
        return;
    }
    if a[0].max(b[0]) < q.env_min[0]
        || a[0].min(b[0]) > q.env_max[0]
        || a[1].max(b[1]) < q.env_min[1]
        || a[1].min(b[1]) > q.env_max[1]
    {
        return;
    }
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len <= q.geom_eps {
        return;
    }
    let cross = ((dx * q.u[1] - dy * q.u[0]) / len).abs();
    if cross < 0.25 {
        return;
    }
    let t0 = (a[0] - q.p[0]) * q.ext_dir[0] + (a[1] - q.p[1]) * q.ext_dir[1];
    let t1 = (b[0] - q.p[0]) * q.ext_dir[0] + (b[1] - q.p[1]) * q.ext_dir[1];
    if t0.max(t1) < q.t_min || t0.min(t1) > q.t_max {
        return;
    }
    let du0 = (a[0] - q.p[0]) * q.u[0] + (a[1] - q.p[1]) * q.u[1];
    let du1 = (b[0] - q.p[0]) * q.u[0] + (b[1] - q.p[1]) * q.u[1];
    if (du1 - du0).abs() <= q.geom_eps {
        let du_mid = 0.5 * (du0 + du1);
        if du_mid.abs() <= q.margin_u_band {
            let lo_t = t0.min(t1).max(q.t_min);
            let hi_t = t0.max(t1).min(q.t_max);
            if lo_t <= hi_t {
                let t_best = if lo_t.abs() <= hi_t.abs() { lo_t } else { hi_t };
                consider_ext_hit(du_mid, t_best, ent_idx, best);
            }
        }
    } else if du0 * du1 <= 0.0 {
        let frac = -du0 / (du1 - du0);
        let tz = t0 + frac * (t1 - t0);
        if tz >= q.t_min && tz <= q.t_max {
            consider_ext_hit(0.0, tz, ent_idx, best);
        }
    } else {
        if t0 >= q.t_min && t0 <= q.t_max && du0.abs() <= q.margin_u_band {
            consider_ext_hit(du0, t0, ent_idx, best);
        }
        if t1 >= q.t_min && t1 <= q.t_max && du1.abs() <= q.margin_u_band {
            consider_ext_hit(du1, t1, ent_idx, best);
        }
    }
}

fn consider_ext_arc(
    arc: &ProjectedArc,
    include_center: bool,
    ent_idx: usize,
    q: &ExtQuery,
    best: &mut Option<ExtHit>,
) {
    visit_arc_datum_points(arc, include_center, q.u, q.n, q.geom_eps, |pt| {
        consider_ext_pt(pt, ent_idx, q, best);
    });
    visit_arc_ext_crossings(arc, q, |tn| {
        consider_ext_hit(0.0, tn, ent_idx, best);
    });
}

fn eval_entity_ext(ent: &SceneEntity, ent_idx: usize, q: &ExtQuery, best: &mut Option<ExtHit>) {
    let et = ent.etype.as_str();
    if et == "POINT" {
        let b = ent.bbox;
        consider_ext_pt([0.5 * (b[0] + b[2]), 0.5 * (b[1] + b[3])], ent_idx, q, best);
        return;
    }
    if let Some(arc) = ent.projected_arc.as_deref() {
        consider_ext_arc(arc, true, ent_idx, q, best);
        return;
    }
    if let Some(segs) = ent.curve_segments.as_deref() {
        for &seg in segs {
            match seg {
                PolyCurveSeg::Line(a, b) => {
                    consider_ext_pt(a, ent_idx, q, best);
                    consider_ext_pt(b, ent_idx, q, best);
                    consider_ext_seg(a, b, ent_idx, q, best);
                }
                PolyCurveSeg::Shallow(arc, [a, b]) => {
                    consider_ext_pt(a, ent_idx, q, best);
                    consider_ext_pt(b, ent_idx, q, best);
                    visit_arc_datum_points(&arc, false, q.u, q.n, q.geom_eps, |pt| {
                        consider_ext_pt(pt, ent_idx, q, best);
                    });
                    consider_ext_seg(a, b, ent_idx, q, best);
                }
                PolyCurveSeg::Arc(arc) => {
                    consider_ext_arc(&arc, false, ent_idx, q, best);
                }
            }
        }
        return;
    }
    if ent.points.len() >= 2 {
        if is_polygonal_entity_type(et) {
            for &pt in &ent.points {
                consider_ext_pt(pt, ent_idx, q, best);
            }
        } else {
            if let Some(&first) = ent.points.first() {
                consider_ext_pt(first, ent_idx, q, best);
            }
            if let Some(&last) = ent.points.last() {
                consider_ext_pt(last, ent_idx, q, best);
            }
        }
        let n_seg = if ent.closed {
            ent.points.len()
        } else {
            ent.points.len() - 1
        };
        for i in 0..n_seg {
            let a = ent.points[i];
            let b = ent.points[(i + 1) % ent.points.len()];
            consider_ext_seg(a, b, ent_idx, q, best);
        }
    }
}

#[inline]
fn severity_rank(sev: &str) -> u8 {
    match sev {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    }
}

/// Bound unitless multi-sheet `sheet_diag` to local feature scale derived from texts and P90
/// dimension spans so distant drawing islands do not explode R-tree query windows or tolerances.
fn effective_dim_scale_ctx(dims: &[DimGeomRecord], scale_ctx: &ScaleContext) -> ScaleContext {
    if scale_ctx.insunits_to_mm.is_some() {
        return *scale_ctx;
    }
    let mut spans: Vec<f64> = dims
        .iter()
        .map(|d| d.measured_cad)
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    let p90_span = if spans.is_empty() {
        0.0
    } else {
        spans.sort_by(f64::total_cmp);
        spans[(spans.len() * 9 / 10).min(spans.len() - 1)]
    };
    let text_synthesized = p90_span > 0.0
        && scale_ctx.sheet_diag > p90_span * 50.0
        && (scale_ctx.median_text_h - scale_ctx.sheet_diag * 0.004).abs()
            <= scale_ctx.sheet_diag * 1e-9;
    let text_cap = if text_synthesized {
        0.0
    } else {
        scale_ctx.median_text_h * 500.0
    };
    let feature_diag_cap = text_cap.max(p90_span * 12.0);
    if feature_diag_cap.is_finite()
        && feature_diag_cap > 0.0
        && feature_diag_cap < scale_ctx.sheet_diag
    {
        let ratio = feature_diag_cap / scale_ctx.sheet_diag;
        return ScaleContext {
            sheet_w: scale_ctx.sheet_w * ratio,
            sheet_h: scale_ctx.sheet_h * ratio,
            sheet_diag: feature_diag_cap,
            median_text_h: scale_ctx.median_text_h.min(feature_diag_cap * 0.05),
            ..*scale_ctx
        };
    }
    *scale_ctx
}

/// Run scale-adaptive dimension anchor snap and chain closure checks.
pub(crate) fn run_dim_geom_audit(
    dims: &[DimGeomRecord],
    scene: &NormalizedScene,
    active_space: &str,
    norm_bbox: Option<[f64; 4]>,
    scale_ctx: &ScaleContext,
) -> DimGeomAuditResult {
    if dims.is_empty() {
        return DimGeomAuditResult::default();
    }

    let eff_ctx = effective_dim_scale_ctx(dims, scale_ctx);
    let anchor_out = audit_dim_anchors(dims, scene, active_space, norm_bbox, &eff_ctx);
    let chain_out = audit_dim_chains(dims, &eff_ctx);

    DimGeomAuditResult {
        anchor_anomalies: anchor_out.0,
        anchor_total: anchor_out.1,
        anchor_truncated: anchor_out.2,
        chain_anomalies: chain_out.0,
        chain_total: chain_out.1,
        chain_truncated: chain_out.2,
    }
}

fn audit_dim_anchors(
    dims: &[DimGeomRecord],
    scene: &NormalizedScene,
    active_space: &str,
    norm_bbox: Option<[f64; 4]>,
    scale_ctx: &ScaleContext,
) -> (Vec<DimAnchorAnomaly>, usize, bool) {
    let geom_eps = scale_ctx.geom_eps().max(1e-9);
    let min_len_sq = (geom_eps * geom_eps).max(crate::MATCH_MIN_LEN_SQ);
    let snap_tol = scale_ctx
        .mm_or_rel_diag(PhysicalMm(3.0), 1.5e-4)
        .value()
        .max(geom_eps * 10.0);
    let local_geom_band = scale_ctx
        .mm_or_rel_diag(PhysicalMm(25.0), 1.5e-3)
        .value()
        .max(snap_tol * 4.0);
    let local_lat_corridor = scale_ctx
        .mm_or_rel_diag(PhysicalMm(150.0), 8e-3)
        .value()
        .max(snap_tol * 10.0);
    let direct_search = scale_ctx
        .mm_or_rel_diag(PhysicalMm(250.0), 1.5e-2)
        .value()
        .max(local_lat_corridor);
    let margin_back_pad = scale_ctx
        .mm_or_rel_diag(PhysicalMm(50.0), 3e-3)
        .value()
        .max(snap_tol * 2.0);
    let margin_ext_min = scale_ctx
        .mm_or_rel_diag(PhysicalMm(1500.0), 0.08)
        .value()
        .max(direct_search);
    let margin_ext_cap = (scale_ctx.sheet_diag * 0.35).max(margin_ext_min);
    let margin_u_band = scale_ctx
        .mm_or_rel_diag(PhysicalMm(250.0), 1.5e-2)
        .value()
        .max(snap_tol * 10.0);
    let high_drift_thresh = scale_ctx
        .mm_or_rel_diag(PhysicalMm(15.0), 8e-4)
        .value()
        .max(snap_tol * 4.0);

    // Optional expanded bbox around filtered region so witness-line targets near the crop edge are kept.
    let expanded_bbox = norm_bbox.map(|b| {
        let pad = margin_ext_cap.min(scale_ctx.sheet_diag * 0.25).max(direct_search);
        [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad]
    });

    // If the layout has no geometric linework at all (e.g. dimension-only synthetic drawings),
    // do not emit spurious anchor anomalies.
    let has_any_geom = scene
        .entities
        .iter()
        .any(|ent| is_auditable_geom_entity(ent, active_space, expanded_bbox));
    if !has_any_geom {
        return (Vec::new(), 0, false);
    }

    let mut anomalies: Vec<DimAnchorAnomaly> = Vec::new();
    for dim in dims {
        if !dim.measured_cad.is_finite() || dim.measured_cad <= geom_eps {
            continue;
        }
        let ux = dim.axis_u[0];
        let uy = dim.axis_u[1];
        let u_len = ux.hypot(uy);
        if !u_len.is_finite() || u_len <= 1e-9 {
            continue;
        }
        let u = [ux / u_len, uy / u_len];
        let n = [-u[1], u[0]];

        for (anchor_which, p) in [("defpoint1", dim.defpoint1), ("defpoint2", dim.defpoint2)] {
            if !(p[0].is_finite() && p[1].is_finite()) {
                continue;
            }
            let dl_n = (p[0] - dim.dim_line_point[0]) * n[0]
                + (p[1] - dim.dim_line_point[1]) * n[1];
            let ext_sign = if dl_n >= 0.0 { 1.0 } else { -1.0 };
            let ext_dir = [n[0] * ext_sign, n[1] * ext_sign];

            // Step A: shortest distance to ANY geometric curve/segment within `local_geom_band`
            let local_env = AABB::from_corners(
                [p[0] - local_geom_band, p[1] - local_geom_band],
                [p[0] + local_geom_band, p[1] + local_geom_band],
            );
            let mut min_any_seg_d = f64::INFINITY;
            for item in scene.entity_rtree.locate_in_envelope_intersecting(local_env) {
                let ent = &scene.entities[item.data];
                if !is_auditable_geom_entity(ent, active_space, expanded_bbox) {
                    continue;
                }
                let d = min_dist_to_entity(ent, p, local_geom_band, geom_eps);
                if d < min_any_seg_d {
                    min_any_seg_d = d;
                }
            }

            // Step B: direct datum snap (vertex, analytic arc extreme, or transverse segment/curve)
            let direct_env = AABB::from_corners(
                [p[0] - direct_search, p[1] - direct_search],
                [p[0] + direct_search, p[1] + direct_search],
            );
            let dq = DirectQuery {
                p,
                u,
                n,
                search_r: direct_search,
                geom_eps,
                min_len_sq,
            };
            let mut best_direct: Option<DirectHit> = None;
            for item in scene.entity_rtree.locate_in_envelope_intersecting(direct_env) {
                let ent_idx = item.data;
                let ent = &scene.entities[ent_idx];
                if !is_auditable_geom_entity(ent, active_space, expanded_bbox) {
                    continue;
                }
                eval_entity_direct(ent, ent_idx, &dq, &mut best_direct);
                if best_direct.is_some_and(|b| b.euclid_dist <= snap_tol) {
                    break;
                }
            }
            if best_direct.is_some_and(|b| b.euclid_dist <= snap_tol) {
                continue;
            }

            // Step C: extension-line projection corridor check
            let (t_min, t_max) = if min_any_seg_d <= local_geom_band {
                (-local_lat_corridor, local_lat_corridor)
            } else {
                let reach = (2.5 * dl_n.abs())
                    .max(0.35 * dim.measured_cad)
                    .clamp(margin_ext_min, margin_ext_cap);
                (-margin_back_pad, reach)
            };

            let mut c_xmin = f64::INFINITY;
            let mut c_ymin = f64::INFINITY;
            let mut c_xmax = f64::NEG_INFINITY;
            let mut c_ymax = f64::NEG_INFINITY;
            for t_val in [t_min, t_max] {
                for u_val in [-margin_u_band, margin_u_band] {
                    let cx = p[0] + t_val * ext_dir[0] + u_val * u[0];
                    let cy = p[1] + t_val * ext_dir[1] + u_val * u[1];
                    c_xmin = c_xmin.min(cx);
                    c_ymin = c_ymin.min(cy);
                    c_xmax = c_xmax.max(cx);
                    c_ymax = c_ymax.max(cy);
                }
            }
            let corr_env = AABB::from_corners([c_xmin, c_ymin], [c_xmax, c_ymax]);
            let eq = ExtQuery {
                p,
                u,
                n,
                ext_dir,
                t_min,
                t_max,
                margin_u_band,
                geom_eps,
                env_min: [c_xmin, c_ymin],
                env_max: [c_xmax, c_ymax],
            };

            let mut best_ext: Option<ExtHit> = None;
            for item in scene.entity_rtree.locate_in_envelope_intersecting(corr_env) {
                let ent_idx = item.data;
                let ent = &scene.entities[ent_idx];
                if !is_auditable_geom_entity(ent, active_space, expanded_bbox) {
                    continue;
                }
                eval_entity_ext(ent, ent_idx, &eq, &mut best_ext);
                if best_ext.is_some_and(|e| e.abs_du <= snap_tol) {
                    break;
                }
            }

            if best_ext.is_some_and(|e| e.abs_du <= snap_tol) {
                continue;
            }

            // Step D: choose the most informative nearest constraining feature to report
            let chosen: Option<(f64, usize)> = match (best_direct, best_ext) {
                (Some(d), Some(e)) => {
                    if d.delta_u.abs() <= e.abs_du
                        || (d.euclid_dist <= local_lat_corridor
                            && e.ext_offset.abs() > local_lat_corridor * 3.0)
                    {
                        Some((d.delta_u, d.ent_idx))
                    } else {
                        Some((e.delta_u, e.ent_idx))
                    }
                }
                (Some(d), None) => Some((d.delta_u, d.ent_idx)),
                (None, Some(e)) => Some((e.delta_u, e.ent_idx)),
                (None, None) => None,
            };

            let (axis_drift_cad, axis_drift_mm, nearest_handle, nearest_layer, kind, severity) =
                if let Some((du, ent_idx)) = chosen {
                    let abs_du = du.abs();
                    let ent = &scene.entities[ent_idx];
                    let is_orphaned =
                        min_any_seg_d > local_geom_band && abs_du > margin_u_band * 0.8;
                    let kind = if is_orphaned {
                        "anchor_orphaned"
                    } else {
                        "anchor_snap_drift"
                    };
                    let sev = if is_orphaned
                        || abs_du >= high_drift_thresh
                        || (abs_du / dim.measured_cad.max(geom_eps)) >= 0.015
                    {
                        "high"
                    } else if abs_du >= snap_tol * 2.0 {
                        "medium"
                    } else {
                        "low"
                    };
                    let drift_mm = scale_ctx
                        .cad_to_mm(CadUnits(du))
                        .map(|m| r2(m.value()));
                    (
                        Some(round_coord(du)),
                        drift_mm,
                        Some(ent.handle_hex.clone()),
                        Some(ent.layer.clone()),
                        kind,
                        sev,
                    )
                } else {
                    (None, None, None, None, "anchor_orphaned", "high")
                };

            anomalies.push(DimAnchorAnomaly {
                handle: dim.handle.clone(),
                layer: dim.layer.clone(),
                x: round_coord(p[0]),
                y: round_coord(p[1]),
                shown: dim.shown.clone(),
                measured_cad: round_coord(dim.measured_cad),
                anchor_which,
                anchor_point: [round_coord(p[0]), round_coord(p[1])],
                axis_drift_cad,
                axis_drift_mm,
                nearest_handle,
                nearest_layer,
                kind,
                severity,
            });
        }
    }

    anomalies.sort_by(|a, b| {
        severity_rank(a.severity)
            .cmp(&severity_rank(b.severity))
            .then_with(|| {
                let da = a.axis_drift_cad.map(f64::abs).unwrap_or(f64::INFINITY);
                let db = b.axis_drift_cad.map(f64::abs).unwrap_or(f64::INFINITY);
                db.total_cmp(&da)
            })
            .then_with(|| a.handle.cmp(&b.handle))
            .then_with(|| a.anchor_which.cmp(b.anchor_which))
    });

    let total = anomalies.len();
    let truncated = total > MAX_DIM_ANCHOR_ANOMALIES;
    anomalies.truncate(MAX_DIM_ANCHOR_ANOMALIES);
    (anomalies, total, truncated)
}

#[derive(Clone)]
struct ChainDim<'a> {
    rec: &'a DimGeomRecord,
    u: [f64; 2],
    n: [f64; 2],
    s0: f64,
    s1: f64,
    span: f64,
    n_line: f64,
    axis_deg: f64,
}

fn infer_displayed_rounding_step(vals: &[f64]) -> f64 {
    if vals.is_empty() {
        return 0.5;
    }
    let all_mult_10 = vals.iter().all(|v| (v / 10.0 - (v / 10.0).round()).abs() < 1e-6);
    if all_mult_10 {
        return 5.0;
    }
    let all_mult_5 = vals.iter().all(|v| (v / 5.0 - (v / 5.0).round()).abs() < 1e-6);
    if all_mult_5 {
        return 2.5;
    }
    let all_int = vals.iter().all(|v| (v - v.round()).abs() < 1e-6);
    if all_int {
        return 0.5;
    }
    0.05
}

fn audit_dim_chains(
    dims: &[DimGeomRecord],
    scale_ctx: &ScaleContext,
) -> (Vec<DimChainAnomaly>, usize, bool) {
    let geom_eps = scale_ctx.geom_eps().max(1e-9);
    let collinear_tol = scale_ctx.collinear_tol().max(geom_eps * 10.0);
    let base_gap_tol = scale_ctx
        .mm_or_rel_diag(PhysicalMm(5.0), 5e-4)
        .value()
        .max(collinear_tol * 2.0);
    let chain_line_tol = scale_ctx
        .mm_or_rel_diag(PhysicalMm(50.0), 3e-3)
        .value()
        .max(scale_ctx.median_text_h * 0.5)
        .max(base_gap_tol * 2.0);
    let base_parallel_band = scale_ctx
        .mm_or_rel_diag(PhysicalMm(1500.0), 0.12)
        .value()
        .max(chain_line_tol * 4.0);
    let base_contain_tol = scale_ctx
        .mm_or_rel_diag(PhysicalMm(15.0), 1e-3)
        .value()
        .max(base_gap_tol * 2.0);

    let mut cdims: Vec<ChainDim<'_>> = Vec::with_capacity(dims.len());
    for rec in dims {
        let len = rec.axis_u[0].hypot(rec.axis_u[1]);
        if !len.is_finite() || len <= 1e-9 || !rec.measured_cad.is_finite() {
            continue;
        }
        let mut ux = rec.axis_u[0] / len;
        let mut uy = rec.axis_u[1] / len;
        if ux < -1e-6 || (ux.abs() <= 1e-6 && uy < 0.0) {
            ux = -ux;
            uy = -uy;
        }
        let u = [ux, uy];
        let n = [-uy, ux];
        let u1 = rec.defpoint1[0] * ux + rec.defpoint1[1] * uy;
        let u2 = rec.defpoint2[0] * ux + rec.defpoint2[1] * uy;
        let s0 = u1.min(u2);
        let s1 = u1.max(u2);
        let span = s1 - s0;
        if !span.is_finite() || span <= base_gap_tol {
            continue;
        }
        let n_line = rec.dim_line_point[0] * n[0] + rec.dim_line_point[1] * n[1];
        if !n_line.is_finite() {
            continue;
        }
        let axis_deg = ((uy.atan2(ux).to_degrees().rem_euclid(180.0)) * 100.0).round() / 100.0;
        cdims.push(ChainDim {
            rec,
            u,
            n,
            s0,
            s1,
            span,
            n_line,
            axis_deg,
        });
    }

    if cdims.len() < 3 {
        return (Vec::new(), 0, false);
    }

    // Sort longest first so overall dimensions are evaluated deterministically.
    cdims.sort_by(|a, b| {
        b.span
            .total_cmp(&a.span)
            .then_with(|| a.rec.handle.cmp(&b.rec.handle))
    });

    let mut anomalies: Vec<DimChainAnomaly> = Vec::new();
    let mut seen_chain_keys: HashSet<(String, Vec<String>)> = HashSet::new();

    for (ti, tot) in cdims.iter().enumerate() {
        let gap_tol = base_gap_tol.max(tot.span * 0.001);
        let contain_tol = base_contain_tol.max((tot.span * 0.005).min(base_contain_tol * 4.0));
        let parallel_band = base_parallel_band.max(tot.span * 0.25);

        let mut cands: Vec<&ChainDim<'_>> = Vec::new();
        for (si, sub) in cdims.iter().enumerate() {
            if si == ti {
                continue;
            }
            let dot = (sub.u[0] * tot.u[0] + sub.u[1] * tot.u[1]).abs();
            if dot < 0.9998 {
                continue;
            }
            if sub.span >= tot.span - 2.0 * gap_tol {
                continue;
            }
            if sub.s0 < tot.s0 - contain_tol || sub.s1 > tot.s1 + contain_tol {
                continue;
            }
            if (sub.n_line - tot.n_line).abs() > parallel_band {
                continue;
            }
            cands.push(sub);
        }

        if cands.len() < 2 {
            continue;
        }

        // Cluster candidate sub-dimensions by their dimension-line normal coordinate `n_line`.
        cands.sort_by(|a, b| a.n_line.total_cmp(&b.n_line));
        let mut clusters: Vec<Vec<&ChainDim<'_>>> = Vec::new();
        for sub in cands {
            if let Some(cl) = clusters
                .iter_mut()
                .find(|cl| (sub.n_line - cl[0].n_line).abs() <= chain_line_tol)
            {
                cl.push(sub);
            } else {
                clusters.push(vec![sub]);
            }
        }

        for mut cl in clusters {
            if cl.len() < 2 {
                continue;
            }
            cl.sort_by(|a, b| {
                a.s0.total_cmp(&b.s0)
                    .then_with(|| a.s1.total_cmp(&b.s1))
                    .then_with(|| a.rec.handle.cmp(&b.rec.handle))
            });

            // Deduplicate identical superimposed sub-dimensions.
            let mut dedup: Vec<&ChainDim<'_>> = Vec::with_capacity(cl.len());
            for sub in cl {
                let dup = dedup.last().is_some_and(|prev| {
                    (sub.s0 - prev.s0).abs() <= collinear_tol
                        && (sub.s1 - prev.s1).abs() <= collinear_tol
                });
                if !dup {
                    dedup.push(sub);
                }
            }
            if dedup.len() < 2 {
                continue;
            }

            let sum_span: f64 = dedup.iter().map(|s| s.span).sum();
            if sum_span < tot.span * 0.50 {
                continue;
            }

            let chain_n = dedup.iter().map(|s| s.n_line).sum::<f64>() / (dedup.len() as f64);
            let u_to_xy = |u_val: f64| -> [f64; 2] {
                [
                    round_coord(u_val * tot.u[0] + chain_n * tot.n[0]),
                    round_coord(u_val * tot.u[1] + chain_n * tot.n[1]),
                ]
            };

            let mut intervals: Vec<DimChainInterval> = Vec::new();
            let mut has_gap = false;
            let mut has_overlap = false;
            let mut max_interval_span = 0.0_f64;

            if dedup[0].s0 - tot.s0 > gap_tol {
                let g = dedup[0].s0 - tot.s0;
                has_gap = true;
                max_interval_span = max_interval_span.max(g);
                intervals.push(DimChainInterval {
                    kind: "start_gap",
                    start_xy: u_to_xy(tot.s0),
                    end_xy: u_to_xy(dedup[0].s0),
                    span_cad: round_coord(g),
                });
            }
            // Sorted by start: a span nested in an earlier one must not pull the covered end back.
            let mut covered_end = dedup[0].s1;
            for sub in &dedup[1..] {
                let gap = sub.s0 - covered_end;
                let overlap_end = sub.s1.min(covered_end);
                let ov = overlap_end - sub.s0;
                if gap > gap_tol {
                    has_gap = true;
                    max_interval_span = max_interval_span.max(gap);
                    intervals.push(DimChainInterval {
                        kind: "internal_gap",
                        start_xy: u_to_xy(covered_end),
                        end_xy: u_to_xy(sub.s0),
                        span_cad: round_coord(gap),
                    });
                } else if ov > gap_tol {
                    has_overlap = true;
                    max_interval_span = max_interval_span.max(ov);
                    intervals.push(DimChainInterval {
                        kind: "overlap",
                        start_xy: u_to_xy(sub.s0),
                        end_xy: u_to_xy(overlap_end),
                        span_cad: round_coord(ov),
                    });
                }
                covered_end = covered_end.max(sub.s1);
            }
            if tot.s1 - covered_end > gap_tol {
                let g = tot.s1 - covered_end;
                has_gap = true;
                max_interval_span = max_interval_span.max(g);
                intervals.push(DimChainInterval {
                    kind: "end_gap",
                    start_xy: u_to_xy(covered_end),
                    end_xy: u_to_xy(tot.s1),
                    span_cad: round_coord(g),
                });
            }

            let sum_meas: f64 = dedup.iter().map(|s| s.rec.measured_cad).sum();
            let geom_diff = tot.rec.measured_cad - sum_meas;

            let all_sub_parsed: Option<Vec<f64>> =
                dedup.iter().map(|s| s.rec.parsed_shown).collect();
            let (sub_sum_parsed, displayed_diff, sum_mismatch) =
                if let (Some(tp), Some(ref subs)) = (tot.rec.parsed_shown, all_sub_parsed) {
                    let sp: f64 = subs.iter().sum();
                    let d = tp - sp;
                    let mut all_vals = subs.clone();
                    all_vals.push(tp);
                    let step = infer_displayed_rounding_step(&all_vals);
                    let slack = ((subs.len() as f64) * step).max(gap_tol);
                    (Some(round_coord(sp)), Some(round_coord(d)), d.abs() > slack)
                } else {
                    (None, None, false)
                };

            if !has_gap && !has_overlap && !sum_mismatch {
                continue;
            }

            let sub_handles: Vec<String> = dedup.iter().map(|s| s.rec.handle.clone()).collect();
            let key = (tot.rec.handle.clone(), sub_handles.clone());
            if !seen_chain_keys.insert(key) {
                continue;
            }

            let kind = if has_gap {
                "chain_gap"
            } else if has_overlap {
                "chain_overlap"
            } else {
                "chain_sum_mismatch"
            };
            let dominant_err = max_interval_span
                .max(geom_diff.abs())
                .max(displayed_diff.map(f64::abs).unwrap_or(0.0));
            let rel_err = dominant_err / tot.rec.measured_cad.max(geom_eps);
            let severity = if dominant_err >= gap_tol * 3.0 || rel_err >= 0.01 {
                "high"
            } else {
                "medium"
            };

            // Report coordinates at the primary gap/overlap midpoint when present, else total dim text.
            let report_xy = intervals
                .first()
                .map(|iv| {
                    [
                        round_coord(0.5 * (iv.start_xy[0] + iv.end_xy[0])),
                        round_coord(0.5 * (iv.start_xy[1] + iv.end_xy[1])),
                    ]
                })
                .unwrap_or([round_coord(tot.rec.text_xy[0]), round_coord(tot.rec.text_xy[1])]);

            anomalies.push(DimChainAnomaly {
                total_handle: tot.rec.handle.clone(),
                total_layer: tot.rec.layer.clone(),
                x: report_xy[0],
                y: report_xy[1],
                total_shown: tot.rec.shown.clone(),
                total_measured_cad: round_coord(tot.rec.measured_cad),
                total_parsed: tot.rec.parsed_shown.map(round_coord),
                sub_handles,
                sub_shown: dedup.iter().map(|s| s.rec.shown.clone()).collect(),
                sub_sum_measured_cad: round_coord(sum_meas),
                sub_sum_parsed,
                geometric_diff_cad: round_coord(geom_diff),
                displayed_diff,
                axis_deg: tot.axis_deg,
                intervals,
                kind,
                severity,
            });
        }
    }

    anomalies.sort_by(|a, b| {
        severity_rank(a.severity)
            .cmp(&severity_rank(b.severity))
            .then_with(|| b.geometric_diff_cad.abs().total_cmp(&a.geometric_diff_cad.abs()))
            .then_with(|| a.total_handle.cmp(&b.total_handle))
    });

    let total = anomalies.len();
    let truncated = total > MAX_DIM_CHAIN_ANOMALIES;
    anomalies.truncate(MAX_DIM_CHAIN_ANOMALIES);
    (anomalies, total, truncated)
}

#[cfg(test)]
mod tests {
    use crate::topology::audit_doc;
    use acadrust::entities::{
        Arc as CadArc, Circle, Dimension, DimensionAligned, DimensionLinear, Line, LwPolyline,
        LwVertex,
    };
    use acadrust::{CadDocument, EntityType, Vector2, Vector3};

    fn make_rect_poly(x0: f64, y0: f64, x1: f64, y1: f64, layer: &str) -> EntityType {
        let mut p = LwPolyline::new();
        p.common.layer = layer.to_string();
        p.is_closed = true;
        p.vertices = vec![
            LwVertex::from_coords(x0, y0),
            LwVertex::from_coords(x1, y0),
            LwVertex::from_coords(x1, y1),
            LwVertex::from_coords(x0, y1),
        ];
        EntityType::LwPolyline(p)
    }

    fn make_vdim(x_anchor: f64, y0: f64, y1: f64, dim_line_x: f64) -> EntityType {
        make_vdim_override(x_anchor, y0, y1, dim_line_x, None)
    }

    fn make_vdim_override(
        x_anchor: f64,
        y0: f64,
        y1: f64,
        dim_line_x: f64,
        override_text: Option<&str>,
    ) -> EntityType {
        let mut d = DimensionLinear::vertical(
            Vector3::new(x_anchor, y0, 0.0),
            Vector3::new(x_anchor, y1, 0.0),
        );
        d.definition_point = Vector3::new(dim_line_x, y1, 0.0);
        d.base.text_middle_point = Vector3::new(dim_line_x, 0.5 * (y0 + y1), 0.0);
        if let Some(txt) = override_text {
            d.base.text = txt.to_string();
        }
        EntityType::Dimension(Box::new(Dimension::Linear(d)))
    }

    fn make_hdim(p1: [f64; 2], p2: [f64; 2], dim_line_y: f64) -> EntityType {
        let mut d = DimensionLinear::horizontal(
            Vector3::new(p1[0], p1[1], 0.0),
            Vector3::new(p2[0], p2[1], 0.0),
        );
        d.definition_point = Vector3::new(p2[0], dim_line_y, 0.0);
        d.base.text_middle_point = Vector3::new(0.5 * (p1[0] + p2[0]), dim_line_y, 0.0);
        EntityType::Dimension(Box::new(Dimension::Linear(d)))
    }

    #[test]
    fn test_clean_snapped_dimensions_and_closed_chain_have_zero_anomalies() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // millimeters

        // Vertical wall at x=0..100, y=0..10000 with horizontal partition at y=2000..2100
        doc.add_entity(make_rect_poly(0.0, 0.0, 100.0, 10000.0, "WALL"))
            .unwrap();
        doc.add_entity(make_rect_poly(100.0, 2000.0, 600.0, 2100.0, "WALL"))
            .unwrap();

        // Cleanly snapped sub-dimensions (0..2100 and 2100..10000) + margin-offset overall 0..10000
        doc.add_entity(make_vdim(100.0, 0.0, 2100.0, -400.0))
            .unwrap();
        doc.add_entity(make_vdim(100.0, 2100.0, 10000.0, -400.0))
            .unwrap();
        // Margin-offset overall dimension (anchors at x=-300 in empty margin, projecting to wall)
        doc.add_entity(make_vdim(-300.0, 0.0, 10000.0, -800.0))
            .unwrap();

        let out = audit_doc(&doc, "Model", false).unwrap();
        assert!(
            out.dim_anchor_anomalies.is_empty(),
            "expected 0 anchor anomalies on clean drawing, got {:?}",
            out.dim_anchor_anomalies
        );
        assert!(
            out.dim_chain_anomalies.is_empty(),
            "expected 0 chain anomalies on closed chain, got {:?}",
            out.dim_chain_anomalies
        );
    }

    #[test]
    fn test_sub_tolerance_anchor_offset_and_dim_only_layout_are_not_flagged() {
        // Negative case 1: sub-tolerance (1.5mm <= 3.0mm snap_tol) offset must not be flagged.
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        doc.add_entity(make_rect_poly(0.0, 0.0, 75.0, 10000.0, "WALL"))
            .unwrap();
        doc.add_entity(make_rect_poly(75.0, 1155.0, 500.0, 1230.0, "WALL"))
            .unwrap();
        doc.add_entity(make_vdim(75.0, 0.0, 1228.5, -500.0))
            .unwrap();

        let out = audit_doc(&doc, "Model", false).unwrap();
        assert!(
            out.dim_anchor_anomalies.is_empty(),
            "sub-tolerance 1.5mm offset must not trigger anchor anomaly: {:?}",
            out.dim_anchor_anomalies
        );

        // Negative case 2: dimension-only layout with zero linework must not emit spurious anomalies.
        let mut dim_only = CadDocument::new();
        dim_only.header.insertion_units = 4;
        dim_only
            .add_entity(make_vdim(0.0, 0.0, 2500.0, -400.0))
            .unwrap();
        let out_empty = audit_doc(&dim_only, "Model", false).unwrap();
        assert!(
            out_empty.dim_anchor_anomalies.is_empty(),
            "dimension-only layout should emit 0 anchor anomalies, got {:?}",
            out_empty.dim_anchor_anomalies
        );
    }

    #[test]
    fn test_analytic_circle_arc_and_bulge_polyline_anchor_snap() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // millimeters

        // 1. Full CIRCLE (ProjectedArc): exact center, 45-deg rotated tangents, and top tangent drift
        doc.add_entity(EntityType::Circle(Circle::from_coords(
            500.0, 500.0, 0.0, 200.0,
        )))
        .unwrap();
        let off = 200.0 * std::f64::consts::FRAC_1_SQRT_2;
        let mut aligned_diag = DimensionAligned::new(
            Vector3::new(500.0 - off, 500.0 - off, 0.0),
            Vector3::new(500.0 + off, 500.0 + off, 0.0),
        );
        aligned_diag.definition_point = Vector3::new(500.0 + off - 150.0, 500.0 + off + 150.0, 0.0);
        aligned_diag.base.text_middle_point = Vector3::new(350.0, 650.0, 0.0);
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(
            aligned_diag,
        ))))
        .unwrap();
        // Clean vertical dim from circle center (500, 500) to top tangent (500, 700)
        doc.add_entity(make_vdim(500.0, 500.0, 700.0, 100.0))
            .unwrap();
        // Mis-snapped vertical dim 20mm above circle top tangent (500, 720) -> -20mm drift
        doc.add_entity(make_vdim(500.0, 500.0, 720.0, 100.0))
            .unwrap();

        // 2. Open ARC (ProjectedArc): exact endpoints at (2300, 500) and (2000, 800)
        doc.add_entity(EntityType::Arc(CadArc::from_coords(
            2000.0,
            500.0,
            0.0,
            300.0,
            0.0,
            std::f64::consts::FRAC_PI_2,
        )))
        .unwrap();
        doc.add_entity(make_hdim([2000.0, 800.0], [2300.0, 500.0], 950.0))
            .unwrap();

        // 3. Closed bulged LWPOLYLINE (PolyCurveSeg::Arc): full circle centered at (3700, 500), R=200
        let mut bulge_circle = LwPolyline::new();
        bulge_circle.common.layer = "CURVE".to_string();
        bulge_circle.is_closed = true;
        bulge_circle.vertices = vec![
            LwVertex::with_bulge(Vector2::new(3500.0, 500.0), 1.0),
            LwVertex::with_bulge(Vector2::new(3900.0, 500.0), 1.0),
        ];
        doc.add_entity(EntityType::LwPolyline(bulge_circle))
            .unwrap();
        // Clean dim spanning bottom (3700, 300) to top (3700, 700) of bulge arcs
        doc.add_entity(make_vdim(3700.0, 300.0, 700.0, 3300.0))
            .unwrap();
        // Mis-snapped dim 22.5mm above bulge top (3700, 722.5) -> -22.5mm drift
        doc.add_entity(make_vdim(3700.0, 300.0, 722.5, 3300.0))
            .unwrap();

        let out = audit_doc(&doc, "Model", false).unwrap();
        assert_eq!(
            out.dim_anchor_anomalies.len(),
            2,
            "expected exactly 2 drifted curve anchors (circle + bulge), got {:?}",
            out.dim_anchor_anomalies
        );
        let circle_drift = out
            .dim_anchor_anomalies
            .iter()
            .find(|a| (a.anchor_point[0] - 500.0).abs() < 1.0)
            .expect("missing drifted circle anchor");
        assert_eq!(circle_drift.kind, "anchor_snap_drift");
        assert_eq!(circle_drift.anchor_which, "defpoint2");
        assert!(
            circle_drift
                .axis_drift_cad
                .is_some_and(|d| (d + 20.0).abs() < 0.5),
            "expected -20mm drift to circle top tangent, got {:?}",
            circle_drift.axis_drift_cad
        );

        let bulge_drift = out
            .dim_anchor_anomalies
            .iter()
            .find(|a| (a.anchor_point[0] - 3700.0).abs() < 1.0)
            .expect("missing drifted bulge polyline anchor");
        assert_eq!(bulge_drift.kind, "anchor_snap_drift");
        assert_eq!(bulge_drift.anchor_which, "defpoint2");
        assert!(
            bulge_drift
                .axis_drift_cad
                .is_some_and(|d| (d + 22.5).abs() < 0.5),
            "expected -22.5mm drift to bulge arc top tangent, got {:?}",
            bulge_drift.axis_drift_cad
        );
    }

    #[test]
    fn test_detects_mis_snapped_anchor_on_parallel_wall_and_orphaned_dim() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // millimeters

        // Vertical wall x=0..75, y=0..10000; horizontal partition y=1155..1230 (thickness 75mm)
        doc.add_entity(make_rect_poly(0.0, 0.0, 75.0, 10000.0, "WALL"))
            .unwrap();
        doc.add_entity(make_rect_poly(75.0, 1155.0, 500.0, 1230.0, "WALL"))
            .unwrap();

        // Dimension anchored on vertical wall x=75, bottom at y=0 (valid), top at y=1207.5
        // (drifted 22.5mm inside the 75mm partition wall — parallel vertical wall must NOT mask it!)
        doc.add_entity(make_vdim(75.0, 0.0, 1207.5, -500.0))
            .unwrap();

        // Orphaned floating dimension in blank margin with no nearby geometry
        doc.add_entity(make_vdim(-400.0, 5000.0, 5600.0, -600.0))
            .unwrap();

        let out = audit_doc(&doc, "Model", false).unwrap();
        let drift = out
            .dim_anchor_anomalies
            .iter()
            .find(|a| a.anchor_which == "defpoint2" && (a.anchor_point[1] - 1207.5).abs() < 0.5);
        assert!(
            drift.is_some(),
            "expected anchor_snap_drift at y=1207.5, got {:?}",
            out.dim_anchor_anomalies
        );
        let drift = drift.unwrap();
        assert_eq!(drift.kind, "anchor_snap_drift");
        assert!(
            drift.axis_drift_cad.is_some_and(|d| (d - 22.5).abs() < 0.5),
            "expected +22.5mm drift to y=1230 wall face, got {:?}",
            drift.axis_drift_cad
        );

        let orphan_count = out
            .dim_anchor_anomalies
            .iter()
            .filter(|a| (a.anchor_point[0] + 400.0).abs() < 1.0)
            .count();
        assert_eq!(
            orphan_count, 2,
            "both anchors of floating dimension should be flagged, got {:?}",
            out.dim_anchor_anomalies
        );
    }

    #[test]
    fn test_detects_broken_dimension_chain_gap_and_overlap() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // millimeters

        // Reference geometry so anchors are valid
        for &y in &[0.0, 3000.0, 5500.0, 6000.0, 10000.0] {
            doc.add_entity(EntityType::Line(Line::from_coords(
                0.0, y, 0.0, 1000.0, y, 0.0,
            )))
            .unwrap();
        }

        // Overall 10000 dim at x=-800; sub-chain at x=-400 misses 5500..6000 (500mm gap!)
        doc.add_entity(make_vdim(0.0, 0.0, 10000.0, -800.0))
            .unwrap();
        doc.add_entity(make_vdim(0.0, 0.0, 3000.0, -400.0)).unwrap();
        doc.add_entity(make_vdim(0.0, 3000.0, 5500.0, -400.0))
            .unwrap();
        doc.add_entity(make_vdim(0.0, 6000.0, 10000.0, -400.0))
            .unwrap();

        let out = audit_doc(&doc, "Model", false).unwrap();
        assert_eq!(out.dim_chain_anomalies.len(), 1);
        let ca = &out.dim_chain_anomalies[0];
        assert_eq!(ca.kind, "chain_gap");
        assert_eq!(ca.severity, "high");
        assert!((ca.geometric_diff_cad - 500.0).abs() < 1.0);
        assert!(ca
            .intervals
            .iter()
            .any(|iv| iv.kind == "internal_gap" && (iv.span_cad - 500.0).abs() < 1.0));

        // Second doc: overlapping sub-dimensions (0..6000 and 5000..10000 => 1000mm overlap)
        let mut doc_ov = CadDocument::new();
        doc_ov.header.insertion_units = 4;
        for &y in &[0.0, 5000.0, 6000.0, 10000.0] {
            doc_ov
                .add_entity(EntityType::Line(Line::from_coords(
                    0.0, y, 0.0, 1000.0, y, 0.0,
                )))
                .unwrap();
        }
        doc_ov
            .add_entity(make_vdim(0.0, 0.0, 10000.0, -800.0))
            .unwrap();
        doc_ov
            .add_entity(make_vdim(0.0, 0.0, 6000.0, -400.0))
            .unwrap();
        doc_ov
            .add_entity(make_vdim(0.0, 5000.0, 10000.0, -400.0))
            .unwrap();

        let out_ov = audit_doc(&doc_ov, "Model", false).unwrap();
        assert_eq!(out_ov.dim_chain_anomalies.len(), 1);
        assert_eq!(out_ov.dim_chain_anomalies[0].kind, "chain_overlap");
        assert!(out_ov.dim_chain_anomalies[0]
            .intervals
            .iter()
            .any(|iv| iv.kind == "overlap" && (iv.span_cad - 1000.0).abs() < 1.0));
    }

    #[test]
    fn test_nested_dimension_does_not_open_a_gap_in_the_chain() {
        let audit_chain = |spans: &[(f64, f64)]| {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4;
            for &(y0, y1) in spans {
                for y in [y0, y1] {
                    doc.add_entity(EntityType::Line(Line::from_coords(0.0, y, 0.0, 1000.0, y, 0.0)))
                        .unwrap();
                }
                doc.add_entity(make_vdim(0.0, y0, y1, -400.0)).unwrap();
            }
            doc.add_entity(make_vdim(0.0, 0.0, 10000.0, -800.0)).unwrap();
            let out = audit_doc(&doc, "Model", false).unwrap();
            assert_eq!(out.dim_chain_anomalies.len(), 1, "{spans:?}");
            let chain = &out.dim_chain_anomalies[0];
            let intervals: Vec<_> = chain
                .intervals
                .iter()
                .map(|iv| (iv.kind, iv.start_xy[1].round(), iv.end_xy[1].round(), iv.span_cad.round()))
                .collect();
            (chain.kind, intervals)
        };

        // 2000..3000 lies inside 0..6000, which reaches the next dimension.
        assert_eq!(
            audit_chain(&[(0.0, 6000.0), (2000.0, 3000.0), (6000.0, 10000.0)]),
            ("chain_overlap", vec![("overlap", 2000.0, 3000.0, 1000.0)])
        );
        // The last dimension by start is nested, so the chain still reaches the end.
        assert_eq!(
            audit_chain(&[(0.0, 4000.0), (4000.0, 10000.0), (5000.0, 6000.0)]),
            ("chain_overlap", vec![("overlap", 5000.0, 6000.0, 1000.0)])
        );
        // A real gap after a nested dimension is measured from the furthest end.
        assert_eq!(
            audit_chain(&[(0.0, 6000.0), (2000.0, 3000.0), (7000.0, 10000.0)]),
            (
                "chain_gap",
                vec![("overlap", 2000.0, 3000.0, 1000.0), ("internal_gap", 6000.0, 7000.0, 1000.0)]
            )
        );
    }

    #[test]
    fn test_chain_boundary_gaps_sum_mismatch_and_rounding_slack() {
        // 1. Boundary gaps: sub-chain covers 400..4500 and 4500..9400 inside overall 0..10000
        let mut doc_bg = CadDocument::new();
        doc_bg.header.insertion_units = 4;
        for &y in &[0.0, 400.0, 4500.0, 9400.0, 10000.0] {
            doc_bg
                .add_entity(EntityType::Line(Line::from_coords(
                    0.0, y, 0.0, 1000.0, y, 0.0,
                )))
                .unwrap();
        }
        doc_bg
            .add_entity(make_vdim(0.0, 0.0, 10000.0, -800.0))
            .unwrap();
        doc_bg
            .add_entity(make_vdim(0.0, 400.0, 4500.0, -400.0))
            .unwrap();
        doc_bg
            .add_entity(make_vdim(0.0, 4500.0, 9400.0, -400.0))
            .unwrap();

        let out_bg = audit_doc(&doc_bg, "Model", false).unwrap();
        assert_eq!(out_bg.dim_chain_anomalies.len(), 1);
        let ca = &out_bg.dim_chain_anomalies[0];
        assert_eq!(ca.kind, "chain_gap");
        assert!(ca
            .intervals
            .iter()
            .any(|iv| iv.kind == "start_gap" && (iv.span_cad - 400.0).abs() < 1.0));
        assert!(ca
            .intervals
            .iter()
            .any(|iv| iv.kind == "end_gap" && (iv.span_cad - 600.0).abs() < 1.0));

        // 2. Geometrically closed chain whose displayed override total disagrees with sub-dim sum
        let mut doc_sum = CadDocument::new();
        doc_sum.header.insertion_units = 4;
        for &y in &[0.0, 3000.0, 10000.0] {
            doc_sum
                .add_entity(EntityType::Line(Line::from_coords(
                    0.0, y, 0.0, 1000.0, y, 0.0,
                )))
                .unwrap();
        }
        doc_sum
            .add_entity(make_vdim_override(0.0, 0.0, 10000.0, -800.0, Some("10500")))
            .unwrap();
        doc_sum
            .add_entity(make_vdim(0.0, 0.0, 3000.0, -400.0))
            .unwrap();
        doc_sum
            .add_entity(make_vdim(0.0, 3000.0, 10000.0, -400.0))
            .unwrap();

        let out_sum = audit_doc(&doc_sum, "Model", false).unwrap();
        assert_eq!(out_sum.dim_chain_anomalies.len(), 1);
        let sm = &out_sum.dim_chain_anomalies[0];
        assert_eq!(sm.kind, "chain_sum_mismatch");
        assert_eq!(sm.severity, "high");
        assert!(sm.intervals.is_empty());
        assert!(sm.displayed_diff.is_some_and(|d| (d - 500.0).abs() < 1.0));

        // 3. Negative case: DIMRND-10 rounded displayed sub-dims within rounding slack => 0 anomalies
        let mut doc_rnd = CadDocument::new();
        doc_rnd.header.insertion_units = 4;
        for &y in &[0.0, 3333.4, 6666.7, 10000.0] {
            doc_rnd
                .add_entity(EntityType::Line(Line::from_coords(
                    0.0, y, 0.0, 1000.0, y, 0.0,
                )))
                .unwrap();
        }
        doc_rnd
            .add_entity(make_vdim(0.0, 0.0, 10000.0, -800.0))
            .unwrap();
        doc_rnd
            .add_entity(make_vdim_override(0.0, 0.0, 3333.4, -400.0, Some("3330")))
            .unwrap();
        doc_rnd
            .add_entity(make_vdim_override(
                0.0,
                3333.4,
                6666.7,
                -400.0,
                Some("3330"),
            ))
            .unwrap();
        doc_rnd
            .add_entity(make_vdim_override(
                0.0,
                6666.7,
                10000.0,
                -400.0,
                Some("3330"),
            ))
            .unwrap();

        let out_rnd = audit_doc(&doc_rnd, "Model", false).unwrap();
        assert!(
            out_rnd.dim_chain_anomalies.is_empty(),
            "DIMRND rounding slack (10mm <= 3*5mm) must not trigger sum mismatch: {:?}",
            out_rnd.dim_chain_anomalies
        );
    }

    #[test]
    fn test_scale_adaptive_thresholds_across_mm_meters_and_unitless() {
        let build_doc = |insunits: i16, k: f64, drift_units: f64| -> CadDocument {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = insunits;
            doc.add_entity(make_rect_poly(0.0, 0.0, 75.0 * k, 10000.0 * k, "WALL"))
                .unwrap();
            doc.add_entity(make_rect_poly(
                75.0 * k,
                1155.0 * k,
                500.0 * k,
                1230.0 * k,
                "WALL",
            ))
            .unwrap();
            doc.add_entity(make_vdim(
                75.0 * k,
                0.0,
                (1230.0 - drift_units) * k,
                -500.0 * k,
            ))
            .unwrap();
            doc
        };

        // Millimeters ($INSUNITS=4) and meters ($INSUNITS=6):
        // 1.5mm offset is accepted; 22.5mm drift is flagged with identical physical drift_mm.
        for (insunits, k) in [(4_i16, 1.0_f64), (6_i16, 1e-3_f64)] {
            let clean = audit_doc(&build_doc(insunits, k, 1.5), "Model", false).unwrap();
            assert!(
                clean.dim_anchor_anomalies.is_empty(),
                "insunits={insunits} sub-tolerance 1.5mm offset should pass: {:?}",
                clean.dim_anchor_anomalies
            );

            let drifted = audit_doc(&build_doc(insunits, k, 22.5), "Model", false).unwrap();
            assert_eq!(drifted.dim_anchor_anomalies.len(), 1);
            let d_mm = drifted.dim_anchor_anomalies[0].axis_drift_mm.unwrap();
            assert!(
                (d_mm - 22.5).abs() < 0.5,
                "insunits={insunits} expected 22.5mm drift, got {d_mm}"
            );
        }

        // Unitless ($INSUNITS=0) across 6 orders of magnitude (micro k=1e-4 vs large k=100.0):
        // thresholds scale purely with sheet_diag (snap_tol ~= 1.5 * k).
        for k in [1e-4_f64, 100.0_f64] {
            let clean = audit_doc(&build_doc(0, k, 0.5), "Model", false).unwrap();
            assert!(
                clean.dim_anchor_anomalies.is_empty(),
                "unitless k={k} sub-threshold 0.5*k offset should pass: {:?}",
                clean.dim_anchor_anomalies
            );

            let drifted = audit_doc(&build_doc(0, k, 22.5), "Model", false).unwrap();
            assert_eq!(drifted.dim_anchor_anomalies.len(), 1);
            let anom = &drifted.dim_anchor_anomalies[0];
            assert_eq!(anom.kind, "anchor_snap_drift");
            assert!(anom.axis_drift_mm.is_none());
            assert!(
                anom.axis_drift_cad
                    .is_some_and(|d| (d - 22.5 * k).abs() <= 0.5 * k),
                "unitless k={k} expected drift {}, got {:?}",
                22.5 * k,
                anom.axis_drift_cad
            );
        }
    }

    #[test]
    fn test_multi_sheet_unitless_canvas_isolates_local_sheet_scale() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 0; // unitless multi-sheet canvas

        // Sheet A at origin with a 22.5-unit drifted anchor on the partition wall
        doc.add_entity(make_rect_poly(0.0, 0.0, 75.0, 10000.0, "WALL"))
            .unwrap();
        doc.add_entity(make_rect_poly(75.0, 1155.0, 500.0, 1230.0, "WALL"))
            .unwrap();
        doc.add_entity(make_vdim(75.0, 0.0, 1230.0, -400.0)).unwrap();
        doc.add_entity(make_vdim(75.0, 0.0, 1207.5, -600.0)).unwrap();

        // Distant Sheet B 20M units away (inflates global sheet_diag to ~20M)
        let ox = 20_000_000.0;
        doc.add_entity(make_rect_poly(ox, 0.0, ox + 75.0, 10000.0, "WALL"))
            .unwrap();
        doc.add_entity(make_rect_poly(ox + 75.0, 1155.0, ox + 500.0, 1230.0, "WALL"))
            .unwrap();
        doc.add_entity(make_vdim(ox + 75.0, 0.0, 1230.0, ox - 400.0))
            .unwrap();

        let out = audit_doc(&doc, "Model", false).unwrap();
        assert_eq!(
            out.dim_anchor_anomalies.len(),
            1,
            "expected only the 22.5-unit drifted anchor on Sheet A, got {:?}",
            out.dim_anchor_anomalies
        );
        let anom = &out.dim_anchor_anomalies[0];
        assert_eq!(anom.kind, "anchor_snap_drift");
        assert_eq!(anom.anchor_which, "defpoint2");
        assert!(
            anom.axis_drift_cad.is_some_and(|d| (d - 22.5).abs() < 0.5),
            "expected +22.5 drift, got {:?}",
            anom.axis_drift_cad
        );
    }
}
