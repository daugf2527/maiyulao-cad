//! Pure-Rust, scale-adaptive geometric dimension auditing:
//! 1. **Anchor Snap Audit (`dim_anchor_anomalies`)**: detects linear/aligned dimension
//!    definition points (`defpoint1` / `defpoint2`) that fail to snap onto any constraining
//!    geometric datum (vertex, endpoint, circle/arc extreme, or transverse curve edge) either
//!    directly or along the dimension's extension-line projection corridor. Crucially, segments
//!    parallel to the measurement axis `u` do NOT constrain position along `u`, catching anchors
//!    that slide inside a wall or float in empty space even when no text override exists.
//! 2. **Dimension Chain Closure Audit (`dim_chain_anomalies`)**: identifies collinear sub-dimension
//!    chains enclosed by a parallel overall/total dimension on the same axis and flags internal or
//!    boundary gaps (undimensioned spans), overlaps, and displayed-sum vs total mismatches.
//!
//! Pure-kernel invariants:
//! - Domain-agnostic and zero-lexicon (no CJK literals, no vendor tokens, no `domains::` imports).
//! - Scale-adaptive across micro-precision, millimeter, meter, and GIS coordinate regimes via
//!   `cad_kernel::ScaleContext`.
//! - `O(log N)` spatial queries via `rstar::RTree` over extracted vertices and curve segments.

use crate::scene_ir::SceneEntity;
use cad_kernel::{CadUnits, PhysicalMm, ScaleContext};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::HashSet;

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

struct GeomSourceMeta {
    handle: String,
    layer: String,
}

#[derive(Clone, Copy)]
struct IndexedVertex {
    pt: [f64; 2],
    meta_idx: usize,
}

#[derive(Clone, Copy)]
struct IndexedSegment {
    a: [f64; 2],
    b: [f64; 2],
    dir: [f64; 2],
    len: f64,
    meta_idx: usize,
}

#[derive(Clone, Copy)]
struct DirectHit {
    euclid_dist: f64,
    delta_u: f64,
    meta_idx: usize,
}

#[derive(Clone, Copy)]
struct ExtHit {
    abs_du: f64,
    delta_u: f64,
    ext_offset: f64,
    meta_idx: usize,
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
fn pt_to_seg_dist_and_foot(p: [f64; 2], seg: &IndexedSegment) -> (f64, [f64; 2]) {
    let t = ((p[0] - seg.a[0]) * seg.dir[0] + (p[1] - seg.a[1]) * seg.dir[1]).clamp(0.0, seg.len);
    let q = [seg.a[0] + t * seg.dir[0], seg.a[1] + t * seg.dir[1]];
    ((p[0] - q[0]).hypot(p[1] - q[1]), q)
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
fn severity_rank(sev: &str) -> u8 {
    match sev {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    }
}

/// Run scale-adaptive dimension anchor snap and chain closure checks.
pub(crate) fn run_dim_geom_audit(
    dims: &[DimGeomRecord],
    scene_entities: &[SceneEntity],
    active_space: &str,
    norm_bbox: Option<[f64; 4]>,
    scale_ctx: &ScaleContext,
) -> DimGeomAuditResult {
    if dims.is_empty() {
        return DimGeomAuditResult::default();
    }

    let anchor_out = audit_dim_anchors(dims, scene_entities, active_space, norm_bbox, scale_ctx);
    let chain_out = audit_dim_chains(dims, scale_ctx);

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
    scene_entities: &[SceneEntity],
    active_space: &str,
    norm_bbox: Option<[f64; 4]>,
    scale_ctx: &ScaleContext,
) -> (Vec<DimAnchorAnomaly>, usize, bool) {
    let geom_eps = scale_ctx.geom_eps().max(1e-9);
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

    let mut metas: Vec<GeomSourceMeta> = Vec::new();
    let mut vertices: Vec<IndexedVertex> = Vec::new();
    let mut segments: Vec<IndexedSegment> = Vec::new();

    for ent in scene_entities {
        if !ent.space.eq_ignore_ascii_case(active_space) {
            continue;
        }
        if ent.occluded_by_wipeout
            || ent.nonplot_in_source
            || ent.layer.eq_ignore_ascii_case("Defpoints")
            || is_non_geom_entity_type(ent.etype.as_str())
        {
            continue;
        }
        if let Some(eb) = expanded_bbox {
            if ent.bbox[2] < eb[0]
                || ent.bbox[0] > eb[2]
                || ent.bbox[3] < eb[1]
                || ent.bbox[1] > eb[3]
            {
                continue;
            }
        }

        let meta_idx = metas.len();
        let before_v = vertices.len();
        let before_s = segments.len();

        let et = ent.etype.as_str();
        let b = ent.bbox;
        if et == "POINT" {
            let cx = 0.5 * (b[0] + b[2]);
            let cy = 0.5 * (b[1] + b[3]);
            if cx.is_finite() && cy.is_finite() {
                vertices.push(IndexedVertex {
                    pt: [cx, cy],
                    meta_idx,
                });
            }
        } else {
            if matches!(et, "CIRCLE" | "ELLIPSE") {
                let cx = 0.5 * (b[0] + b[2]);
                let cy = 0.5 * (b[1] + b[3]);
                for pt in [[cx, cy], [b[0], cy], [b[2], cy], [cx, b[1]], [cx, b[3]]] {
                    if pt[0].is_finite() && pt[1].is_finite() {
                        vertices.push(IndexedVertex { pt, meta_idx });
                    }
                }
            } else if et == "ARC" {
                let cx = 0.5 * (b[0] + b[2]);
                let cy = 0.5 * (b[1] + b[3]);
                for pt in [[b[0], cy], [b[2], cy], [cx, b[1]], [cx, b[3]]] {
                    if pt[0].is_finite() && pt[1].is_finite() {
                        vertices.push(IndexedVertex { pt, meta_idx });
                    }
                }
            }

            if ent.points.len() >= 2 {
                if matches!(et, "LINE" | "LWPOLYLINE" | "POLYLINE2D" | "POLYLINE" | "SOLID" | "3DFACE") {
                    for &pt in &ent.points {
                        if pt[0].is_finite() && pt[1].is_finite() {
                            vertices.push(IndexedVertex { pt, meta_idx });
                        }
                    }
                    let n_seg = if ent.closed {
                        ent.points.len()
                    } else {
                        ent.points.len() - 1
                    };
                    for i in 0..n_seg {
                        let a = ent.points[i];
                        let bp = ent.points[(i + 1) % ent.points.len()];
                        if !(a[0].is_finite()
                            && a[1].is_finite()
                            && bp[0].is_finite()
                            && bp[1].is_finite())
                        {
                            continue;
                        }
                        let dx = bp[0] - a[0];
                        let dy = bp[1] - a[1];
                        let len = dx.hypot(dy);
                        if len > geom_eps {
                            segments.push(IndexedSegment {
                                a,
                                b: bp,
                                dir: [dx / len, dy / len],
                                len,
                                meta_idx,
                            });
                        }
                    }
                } else {
                    // Sampled curves (ARC / SPLINE / CIRCLE / ELLIPSE)
                    if let Some(&first) = ent.points.first() {
                        if first[0].is_finite() && first[1].is_finite() {
                            vertices.push(IndexedVertex { pt: first, meta_idx });
                        }
                    }
                    if let Some(&last) = ent.points.last() {
                        if last[0].is_finite() && last[1].is_finite() {
                            vertices.push(IndexedVertex { pt: last, meta_idx });
                        }
                    }
                    for i in 0..(ent.points.len() - 1) {
                        let a = ent.points[i];
                        let bp = ent.points[i + 1];
                        if !(a[0].is_finite()
                            && a[1].is_finite()
                            && bp[0].is_finite()
                            && bp[1].is_finite())
                        {
                            continue;
                        }
                        let dx = bp[0] - a[0];
                        let dy = bp[1] - a[1];
                        let len = dx.hypot(dy);
                        if len > geom_eps {
                            segments.push(IndexedSegment {
                                a,
                                b: bp,
                                dir: [dx / len, dy / len],
                                len,
                                meta_idx,
                            });
                        }
                    }
                }
            }
        }

        if vertices.len() > before_v || segments.len() > before_s {
            metas.push(GeomSourceMeta {
                handle: ent.handle_hex.clone(),
                layer: ent.layer.clone(),
            });
        }
    }

    // If the layout has no geometric linework at all (e.g. dimension-only synthetic drawings),
    // do not emit spurious anchor anomalies.
    if vertices.is_empty() && segments.is_empty() {
        return (Vec::new(), 0, false);
    }

    let vertex_rtree = RTree::bulk_load(
        vertices
            .iter()
            .enumerate()
            .map(|(idx, v)| GeomWithData::new(v.pt, idx))
            .collect::<Vec<_>>(),
    );
    let seg_rtree = RTree::bulk_load(
        segments
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                let lo = [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])];
                let hi = [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])];
                GeomWithData::new(Rectangle::from_corners(lo, hi), idx)
            })
            .collect::<Vec<_>>(),
    );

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

            // Step A: shortest distance to ANY geometric segment within `local_geom_band`
            let local_env = AABB::from_corners(
                [p[0] - local_geom_band, p[1] - local_geom_band],
                [p[0] + local_geom_band, p[1] + local_geom_band],
            );
            let mut min_any_seg_d = f64::INFINITY;
            for item in seg_rtree.locate_in_envelope_intersecting(local_env) {
                let (d, _) = pt_to_seg_dist_and_foot(p, &segments[item.data]);
                if d < min_any_seg_d {
                    min_any_seg_d = d;
                }
            }

            // Step B: direct datum snap (vertex OR transverse segment with |seg_dir x u| >= 0.25)
            let direct_env = AABB::from_corners(
                [p[0] - direct_search, p[1] - direct_search],
                [p[0] + direct_search, p[1] + direct_search],
            );
            let mut best_direct: Option<DirectHit> = None;
            for item in vertex_rtree.locate_in_envelope_intersecting(direct_env) {
                let v = &vertices[item.data];
                let d = (v.pt[0] - p[0]).hypot(v.pt[1] - p[1]);
                if d <= direct_search && best_direct.map_or(true, |b| d < b.euclid_dist) {
                    let du = (v.pt[0] - p[0]) * u[0] + (v.pt[1] - p[1]) * u[1];
                    best_direct = Some(DirectHit {
                        euclid_dist: d,
                        delta_u: du,
                        meta_idx: v.meta_idx,
                    });
                }
            }
            for item in seg_rtree.locate_in_envelope_intersecting(direct_env) {
                let s = &segments[item.data];
                let cross = (s.dir[0] * u[1] - s.dir[1] * u[0]).abs();
                if cross < 0.25 {
                    continue;
                }
                let (d, foot) = pt_to_seg_dist_and_foot(p, s);
                if d <= direct_search && best_direct.map_or(true, |b| d < b.euclid_dist) {
                    let du = (foot[0] - p[0]) * u[0] + (foot[1] - p[1]) * u[1];
                    best_direct = Some(DirectHit {
                        euclid_dist: d,
                        delta_u: du,
                        meta_idx: s.meta_idx,
                    });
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

            let mut best_ext: Option<ExtHit> = None;
            let mut consider_ext = |du: f64, tn: f64, meta_idx: usize| {
                let abs_du = du.abs();
                let better = match best_ext {
                    None => true,
                    Some(prev) => {
                        abs_du < prev.abs_du - 1e-9
                            || ((abs_du - prev.abs_du).abs() <= 1e-9
                                && tn.abs() < prev.ext_offset.abs())
                    }
                };
                if better {
                    best_ext = Some(ExtHit {
                        abs_du,
                        delta_u: du,
                        ext_offset: tn,
                        meta_idx,
                    });
                }
            };

            for item in vertex_rtree.locate_in_envelope_intersecting(corr_env) {
                let v = &vertices[item.data];
                let tn = (v.pt[0] - p[0]) * ext_dir[0] + (v.pt[1] - p[1]) * ext_dir[1];
                if tn < t_min || tn > t_max {
                    continue;
                }
                let du = (v.pt[0] - p[0]) * u[0] + (v.pt[1] - p[1]) * u[1];
                if du.abs() <= margin_u_band {
                    consider_ext(du, tn, v.meta_idx);
                }
            }

            for item in seg_rtree.locate_in_envelope_intersecting(corr_env) {
                let s = &segments[item.data];
                let cross = (s.dir[0] * u[1] - s.dir[1] * u[0]).abs();
                if cross < 0.25 {
                    continue;
                }
                let t0 = (s.a[0] - p[0]) * ext_dir[0] + (s.a[1] - p[1]) * ext_dir[1];
                let t1 = (s.b[0] - p[0]) * ext_dir[0] + (s.b[1] - p[1]) * ext_dir[1];
                if t0.max(t1) < t_min || t0.min(t1) > t_max {
                    continue;
                }
                let du0 = (s.a[0] - p[0]) * u[0] + (s.a[1] - p[1]) * u[1];
                let du1 = (s.b[0] - p[0]) * u[0] + (s.b[1] - p[1]) * u[1];
                if (du1 - du0).abs() <= geom_eps {
                    let du_mid = 0.5 * (du0 + du1);
                    if du_mid.abs() <= margin_u_band {
                        let lo_t = t0.min(t1).max(t_min);
                        let hi_t = t0.max(t1).min(t_max);
                        if lo_t <= hi_t {
                            let t_best = if lo_t.abs() <= hi_t.abs() { lo_t } else { hi_t };
                            consider_ext(du_mid, t_best, s.meta_idx);
                        }
                    }
                } else if du0 * du1 <= 0.0 {
                    let frac = -du0 / (du1 - du0);
                    let tz = t0 + frac * (t1 - t0);
                    if tz >= t_min && tz <= t_max {
                        consider_ext(0.0, tz, s.meta_idx);
                    }
                } else {
                    if t0 >= t_min && t0 <= t_max && du0.abs() <= margin_u_band {
                        consider_ext(du0, t0, s.meta_idx);
                    }
                    if t1 >= t_min && t1 <= t_max && du1.abs() <= margin_u_band {
                        consider_ext(du1, t1, s.meta_idx);
                    }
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
                        Some((d.delta_u, d.meta_idx))
                    } else {
                        Some((e.delta_u, e.meta_idx))
                    }
                }
                (Some(d), None) => Some((d.delta_u, d.meta_idx)),
                (None, Some(e)) => Some((e.delta_u, e.meta_idx)),
                (None, None) => None,
            };

            let (axis_drift_cad, axis_drift_mm, nearest_handle, nearest_layer, kind, severity) =
                if let Some((du, m_idx)) = chosen {
                    let abs_du = du.abs();
                    let meta = &metas[m_idx];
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
                        Some(meta.handle.clone()),
                        Some(meta.layer.clone()),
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
            for i in 0..(dedup.len() - 1) {
                let diff = dedup[i + 1].s0 - dedup[i].s1;
                if diff > gap_tol {
                    has_gap = true;
                    max_interval_span = max_interval_span.max(diff);
                    intervals.push(DimChainInterval {
                        kind: "internal_gap",
                        start_xy: u_to_xy(dedup[i].s1),
                        end_xy: u_to_xy(dedup[i + 1].s0),
                        span_cad: round_coord(diff),
                    });
                } else if diff < -gap_tol {
                    let ov = -diff;
                    has_overlap = true;
                    max_interval_span = max_interval_span.max(ov);
                    intervals.push(DimChainInterval {
                        kind: "overlap",
                        start_xy: u_to_xy(dedup[i + 1].s0),
                        end_xy: u_to_xy(dedup[i].s1),
                        span_cad: round_coord(ov),
                    });
                }
            }
            if tot.s1 - dedup[dedup.len() - 1].s1 > gap_tol {
                let g = tot.s1 - dedup[dedup.len() - 1].s1;
                has_gap = true;
                max_interval_span = max_interval_span.max(g);
                intervals.push(DimChainInterval {
                    kind: "end_gap",
                    start_xy: u_to_xy(dedup[dedup.len() - 1].s1),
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
    use super::*;
    use crate::topology::audit_doc;
    use acadrust::entities::{Dimension, DimensionLinear, Line, LwPolyline, LwVertex};
    use acadrust::{CadDocument, EntityType, Vector3};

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
        let mut d = DimensionLinear::vertical(
            Vector3::new(x_anchor, y0, 0.0),
            Vector3::new(x_anchor, y1, 0.0),
        );
        d.definition_point = Vector3::new(dim_line_x, y1, 0.0);
        d.base.text_middle_point = Vector3::new(dim_line_x, 0.5 * (y0 + y1), 0.0);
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
    fn test_scale_invariance_mm_vs_meters() {
        let build_doc = |insunits: i16, k: f64| -> CadDocument {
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
            doc.add_entity(make_vdim(75.0 * k, 0.0, 1207.5 * k, -500.0 * k))
                .unwrap();
            doc
        };

        let out_mm = audit_doc(&build_doc(4, 1.0), "Model", false).unwrap();
        let out_m = audit_doc(&build_doc(6, 1e-3), "Model", false).unwrap();
        assert_eq!(out_mm.dim_anchor_anomalies.len(), 1);
        assert_eq!(out_m.dim_anchor_anomalies.len(), 1);
        let d_mm = out_mm.dim_anchor_anomalies[0].axis_drift_mm.unwrap();
        let d_m = out_m.dim_anchor_anomalies[0].axis_drift_mm.unwrap();
        assert!(
            (d_mm - 22.5).abs() < 0.5 && (d_m - 22.5).abs() < 0.5,
            "mm={d_mm}, m={d_m}"
        );
    }
}
