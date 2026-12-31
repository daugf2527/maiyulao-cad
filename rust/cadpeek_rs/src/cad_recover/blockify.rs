//! Repeated 2D symbol & anchor-OBB subgraph clustering (`Blockify`) for flattened vector PDFs.
//!
//! Recovers `BlockRecord` (`PDF_BLK_1`, ...) + `EntityType::Insert` instances from pure exploded
//! 2D geometry (`Line`, `LwPolyline`, `Arc`, `Circle`, `Ellipse`) using:
//! - Dual candidate extraction: (A) connected / strictly-enclosed spatial islands, and
//!   (B) anchor-directed AABB + 45°-sector OBB induced subgraphs $S(a)$ around curved/closed
//!   local anchors so doors and windows sharing vertices with layer-`"0"` walls separate cleanly.
//! - $E(2)$ rigid-isometry canonical frame alignment (translation + rotation + mirror `scale_y = ±1`)
//!   with exact 1-to-1 primitive Hausdorff verification (immune to $C_4$ PCA sign flips).
//! - Five falsification gates:
//!   - **G1 (MDL Compression)**: `m >= 2`, `k >= 2`, and net entity savings `(m - 1) * (k - 1) >= 2`.
//!   - **G2 (1D Parallel-Strip / Stair Rejector)**: rejects parallel-only line bundles and inline
//!     double/triple-line wall piers abutting external walls at both ends.
//!   - **G3 (2D Thickness)**: rejects collinear broken line chains.
//!   - **G4 (Annotation Isolation)**: never absorbs `Text`, `MText`, or `Dimension`.
//!   - **G5 (Disjoint Handle Packing)**: greedy maximum-savings independent set.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::{FRAC_1_SQRT_2, PI, TAU};

use acadrust::entities::Insert;
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, EntityType, Handle, Vector2, Vector3};
use petgraph::unionfind::UnionFind;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};

use super::angle_diff_pi;

const MIN_SUBGRAPH_PRIMS: usize = 2;
const MAX_SUBGRAPH_PRIMS: usize = 48;
const MAX_ANCHOR_SHEET_FRAC: f64 = 0.24;
const MAX_INLINE_BLOCK_SUMMARIES: usize = 64;

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct RecoveredBlockSummary {
    pub name: String,
    pub insert_count: usize,
    pub entity_count: usize,
    pub layer: String,
    pub sample_insert_handle: String,
    pub sample_bbox: [f64; 4],
    pub crop_bbox: [f64; 4],
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct SingletonSymbolRoi {
    pub handles: Vec<String>,
    pub entity_count: usize,
    pub layer: String,
    pub centroid: [f64; 2],
    pub bbox: [f64; 4],
    pub crop_bbox: [f64; 4],
}

#[derive(Debug, Clone, Default)]
pub(crate) struct BlockifyReport {
    pub blocks_recovered: usize,
    pub inserts_recovered: usize,
    pub attributes_recovered: usize,
    pub primitives_replaced: usize,
    pub recovered_blocks: Vec<RecoveredBlockSummary>,
    pub recovered_blocks_truncated: bool,
    pub singleton_symbols: Vec<SingletonSymbolRoi>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum PrimKind {
    Line,
    OpenPoly,
    ClosedPoly,
    Arc,
    Circle,
    Ellipse,
}

#[derive(Clone)]
struct Prim2D {
    handle: Handle,
    kind: PrimKind,
    layer: String,
    bbox: [f64; 4],
    length: f64,
    samples: Vec<[f64; 2]>,
    line_theta: Option<f64>,
    arc_center_radius: Option<([f64; 2], f64)>,
    is_anchor: bool,
    is_curved_arc: bool,
}

#[derive(Clone)]
struct SubgraphCand {
    prim_idxs: Vec<usize>,
    handles: Vec<Handle>,
    centroid: [f64; 2],
    total_len: f64,
    diag: f64,
    rho_diag: f64,
    rho_shape: f64,
    type_sig: [u16; 6],
}

#[derive(Clone, Copy)]
struct Pose2D {
    rot_rad: f64,
    sy: f64,
}

fn bbox_contains(outer: [f64; 4], inner: [f64; 4], pad: f64) -> bool {
    inner[0] >= outer[0] - pad
        && inner[1] >= outer[1] - pad
        && inner[2] <= outer[2] + pad
        && inner[3] <= outer[3] + pad
}

fn sample_lwpolyline_2d(lp: &acadrust::entities::LwPolyline) -> Option<Prim2D> {
    if lp.vertices.len() < 2 {
        return None;
    }
    let pts: Vec<[f64; 2]> = lp
        .vertices
        .iter()
        .map(|v| [v.location.x, v.location.y])
        .collect();
    if pts.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
        return None;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in &pts {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    let mut len = 0.0_f64;
    for w in pts.windows(2) {
        len += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
    }
    if lp.is_closed && pts.len() >= 3 {
        let a = pts[0];
        let b = pts[pts.len() - 1];
        len += (a[0] - b[0]).hypot(a[1] - b[1]);
    }
    if len <= 1e-5 {
        return None;
    }
    let has_bulge = lp.vertices.iter().any(|v| v.bulge.abs() > 1e-4);
    let chord = (pts[pts.len() - 1][0] - pts[0][0]).hypot(pts[pts.len() - 1][1] - pts[0][1]);
    let is_curved_open =
        !lp.is_closed && (has_bulge || (pts.len() >= 5 && len > 1.04 * chord && chord > 1e-4));
    let step = (pts.len() / 12).max(1);
    let mut samples: Vec<[f64; 2]> = pts.iter().step_by(step).copied().collect();
    if let Some(&last) = pts.last() {
        if samples.last() != Some(&last) {
            samples.push(last);
        }
    }
    Some(Prim2D {
        handle: lp.common.handle,
        kind: if lp.is_closed {
            PrimKind::ClosedPoly
        } else {
            PrimKind::OpenPoly
        },
        layer: lp.common.layer.clone(),
        bbox: [min_x, min_y, max_x, max_y],
        length: len,
        samples,
        line_theta: None,
        arc_center_radius: None,
        is_anchor: lp.is_closed || is_curved_open,
        is_curved_arc: is_curved_open,
    })
}

fn bbox_of_samples(samples: &[[f64; 2]]) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in samples {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    [min_x, min_y, max_x, max_y]
}

fn sample_entity_2d(e: &EntityType) -> Option<Prim2D> {
    match e {
        EntityType::Line(l) if l.start.z.abs() <= 1e-4 && l.end.z.abs() <= 1e-4 => {
            let p0 = [l.start.x, l.start.y];
            let p1 = [l.end.x, l.end.y];
            let len = (p1[0] - p0[0]).hypot(p1[1] - p0[1]);
            if !len.is_finite() || len <= 1e-5 {
                return None;
            }
            let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
            let theta = (p1[1] - p0[1]).atan2(p1[0] - p0[0]).rem_euclid(PI);
            Some(Prim2D {
                handle: l.common.handle,
                kind: PrimKind::Line,
                layer: l.common.layer.clone(),
                bbox: [p0[0].min(p1[0]), p0[1].min(p1[1]), p0[0].max(p1[0]), p0[1].max(p1[1])],
                length: len,
                samples: vec![p0, mid, p1],
                line_theta: Some(theta),
                arc_center_radius: None,
                is_anchor: false,
                is_curved_arc: false,
            })
        }
        EntityType::LwPolyline(lp) => sample_lwpolyline_2d(lp),
        EntityType::Circle(c) if c.radius.is_finite() && c.radius > 1e-5 => {
            let r = c.radius;
            let samples: Vec<[f64; 2]> = (0..8)
                .map(|k| {
                    let a = TAU * (k as f64) / 8.0;
                    [c.center.x + r * a.cos(), c.center.y + r * a.sin()]
                })
                .collect();
            Some(Prim2D {
                handle: c.common.handle,
                kind: PrimKind::Circle,
                layer: c.common.layer.clone(),
                bbox: [c.center.x - r, c.center.y - r, c.center.x + r, c.center.y + r],
                length: TAU * r,
                samples,
                line_theta: None,
                arc_center_radius: None,
                is_anchor: true,
                is_curved_arc: false,
            })
        }
        EntityType::Arc(a) if a.radius.is_finite() && a.radius > 1e-5 => {
            let r = a.radius;
            let sweep = (a.end_angle - a.start_angle).rem_euclid(TAU);
            let eff_sweep = if sweep <= 1e-6 { TAU } else { sweep };
            let samples: Vec<[f64; 2]> = (0..=8)
                .map(|k| {
                    let ang = a.start_angle + eff_sweep * (k as f64) / 8.0;
                    [a.center.x + r * ang.cos(), a.center.y + r * ang.sin()]
                })
                .collect();
            Some(Prim2D {
                handle: a.common.handle,
                kind: PrimKind::Arc,
                layer: a.common.layer.clone(),
                bbox: bbox_of_samples(&samples),
                length: r * eff_sweep,
                samples,
                line_theta: None,
                arc_center_radius: Some(([a.center.x, a.center.y], r)),
                is_anchor: true,
                is_curved_arc: true,
            })
        }
        EntityType::Ellipse(el) => {
            let a_len = el.major_axis.x.hypot(el.major_axis.y);
            if !a_len.is_finite() || a_len <= 1e-5 || !el.minor_axis_ratio.is_finite() {
                return None;
            }
            let b_len = a_len * el.minor_axis_ratio.abs();
            let (ux, uy) = (el.major_axis.x / a_len, el.major_axis.y / a_len);
            let samples: Vec<[f64; 2]> = (0..8)
                .map(|k| {
                    let t = TAU * (k as f64) / 8.0;
                    let (lx, ly) = (a_len * t.cos(), b_len * t.sin());
                    [el.center.x + lx * ux - ly * uy, el.center.y + lx * uy + ly * ux]
                })
                .collect();
            Some(Prim2D {
                handle: el.common.handle,
                kind: PrimKind::Ellipse,
                layer: el.common.layer.clone(),
                bbox: bbox_of_samples(&samples),
                length: PI * (a_len + b_len),
                samples,
                line_theta: None,
                arc_center_radius: None,
                is_anchor: true,
                is_curved_arc: false,
            })
        }
        _ => None,
    }
}

fn bboxes_overlap(a: [f64; 4], b: [f64; 4], pad: f64) -> bool {
    a[0] <= b[2] + pad && a[2] >= b[0] - pad && a[1] <= b[3] + pad && a[3] >= b[1] - pad
}

fn prim_touches_or_encloses(a: &Prim2D, b: &Prim2D, eps: f64) -> bool {
    let pad = eps * 2.5;
    if !bboxes_overlap(a.bbox, b.bbox, pad) {
        return false;
    }
    if matches!(a.kind, PrimKind::ClosedPoly | PrimKind::Circle) && bbox_contains(a.bbox, b.bbox, eps)
    {
        return true;
    }
    if matches!(b.kind, PrimKind::ClosedPoly | PrimKind::Circle) && bbox_contains(b.bbox, a.bbox, eps)
    {
        return true;
    }
    for pa in &a.samples {
        for pb in &b.samples {
            if (pa[0] - pb[0]).hypot(pa[1] - pb[1]) <= pad {
                return true;
            }
        }
    }
    false
}

/// Probe R*-tree along segment AABBs for large/long primitives so 200m diagonal contour lines
/// do not scan tens of thousands of unrelated entities inside their bounding rectangle.
fn for_each_touch_candidate(
    p: &Prim2D,
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    eps: f64,
    mut visit: impl FnMut(usize),
) {
    let pad = 2.5 * eps;
    let max_dim = (p.bbox[2] - p.bbox[0]).max(p.bbox[3] - p.bbox[1]);
    if max_dim <= 16.0 * eps || p.samples.len() < 2 {
        let env = AABB::from_corners(
            [p.bbox[0] - pad, p.bbox[1] - pad],
            [p.bbox[2] + pad, p.bbox[3] + pad],
        );
        for it in tree.locate_in_envelope_intersecting(env) {
            visit(it.data);
        }
        return;
    }
    let mut seen = HashSet::new();
    for w in p.samples.windows(2) {
        let env = AABB::from_corners(
            [w[0][0].min(w[1][0]) - pad, w[0][1].min(w[1][1]) - pad],
            [w[0][0].max(w[1][0]) + pad, w[0][1].max(w[1][1]) + pad],
        );
        for it in tree.locate_in_envelope_intersecting(env) {
            if seen.insert(it.data) {
                visit(it.data);
            }
        }
    }
}

/// Reject 1D parallel-line bundles (stairs/hatch lines) and inline double/triple-line wall piers
/// abutting external geometry at both short ends (**Gate G2 & G3**).
fn passes_structural_gates(
    idxs: &[usize],
    prims: &[Prim2D],
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    eps: f64,
) -> bool {
    if idxs.len() < MIN_SUBGRAPH_PRIMS || idxs.len() > MAX_SUBGRAPH_PRIMS {
        return false;
    }
    // Gate G2a: Reject if all primitives are parallel lines.
    if idxs.iter().all(|&i| prims[i].kind == PrimKind::Line) {
        let th0 = prims[idxs[0]].line_theta.unwrap_or(0.0);
        if idxs
            .iter()
            .all(|&i| angle_diff_pi(prims[i].line_theta.unwrap_or(0.0), th0) <= 4.5_f64.to_radians())
        {
            return false;
        }
    }

    // Gate G3: Require true 2D thickness across all sample points (reject collinear chains).
    let mut pts = Vec::new();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &i in idxs {
        min_x = min_x.min(prims[i].bbox[0]);
        min_y = min_y.min(prims[i].bbox[1]);
        max_x = max_x.max(prims[i].bbox[2]);
        max_y = max_y.max(prims[i].bbox[3]);
        pts.extend_from_slice(&prims[i].samples);
    }
    if pts.len() < 3 {
        return false;
    }
    let n = pts.len() as f64;
    let cx = pts.iter().map(|p| p[0]).sum::<f64>() / n;
    let cy = pts.iter().map(|p| p[1]).sum::<f64>() / n;
    let mut cxx = 0.0;
    let mut cyy = 0.0;
    let mut cxy = 0.0;
    for p in &pts {
        let dx = p[0] - cx;
        let dy = p[1] - cy;
        cxx += dx * dx;
        cyy += dy * dy;
        cxy += dx * dy;
    }
    let tr = (cxx + cyy) / n;
    let disc = (((cxx - cyy) / n).powi(2) + 4.0 * (cxy / n).powi(2)).sqrt();
    let min_std = (0.5 * (tr - disc)).max(0.0).sqrt();
    if min_std < 3.0 * eps {
        return false;
    }

    // Gate G2b: Reject slender inline wall piers (`1` closed rect aspect >= 4.5 + only longitudinal
    // lines parallel to the long axis, touching external geometry outside the subgraph).
    let closed_cnt = idxs
        .iter()
        .filter(|&&i| prims[i].kind == PrimKind::ClosedPoly)
        .count();
    let line_cnt = idxs.iter().filter(|&&i| prims[i].kind == PrimKind::Line).count();
    if closed_cnt == 1 && closed_cnt + line_cnt == idxs.len() && line_cnt >= 1 {
        let w = (max_x - min_x).max(1e-9);
        let h = (max_y - min_y).max(1e-9);
        let aspect = w.max(h) / w.min(h);
        if aspect >= 4.5 {
            let long_th = if w >= h { 0.0 } else { PI * 0.5 };
            let all_longitudinal = idxs
                .iter()
                .filter(|&&i| prims[i].kind == PrimKind::Line)
                .all(|&i| {
                    angle_diff_pi(prims[i].line_theta.unwrap_or(0.0), long_th)
                        <= 6.0_f64.to_radians()
                });
            if all_longitudinal {
                let member_set: HashSet<usize> = idxs.iter().copied().collect();
                let env = AABB::from_corners(
                    [min_x - 3.0 * eps, min_y - 3.0 * eps],
                    [max_x + 3.0 * eps, max_y + 3.0 * eps],
                );
                let touches_ext = tree
                    .locate_in_envelope_intersecting(env)
                    .any(|it| !member_set.contains(&it.data));
                if touches_ext {
                    return false;
                }
            }
        }
    }
    if idxs.len() == 2 && !passes_pair_boundary_gate(idxs, prims, tree, eps) {
        return false;
    }
    true
}

/// Gate G2c: Prevent 2-primitive boundary corners/fillets attached to external host contours
/// from splitting closed host polygons into `PDF_BLK_{n}`. Isolated pairs, radial door swings,
/// and strictly enclosed container marks remain eligible.
fn passes_pair_boundary_gate(
    idxs: &[usize],
    prims: &[Prim2D],
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    eps: f64,
) -> bool {
    let [i0, i1] = idxs else {
        return true;
    };
    let (a, b) = (&prims[*i0], &prims[*i1]);
    let mut touches_external = false;
    for p_ext in [a, b] {
        for_each_touch_candidate(p_ext, tree, eps, |k| {
            if !touches_external
                && k != *i0
                && k != *i1
                && prim_touches_or_encloses(p_ext, &prims[k], eps)
            {
                touches_external = true;
            }
        });
        if touches_external {
            break;
        }
    }
    if !touches_external {
        return true;
    }
    if (matches!(a.kind, PrimKind::ClosedPoly | PrimKind::Circle) && bbox_contains(a.bbox, b.bbox, eps))
        || (matches!(b.kind, PrimKind::ClosedPoly | PrimKind::Circle)
            && bbox_contains(b.bbox, a.bbox, eps))
    {
        return true;
    }
    let (arc_p, line_p) = match (a.is_curved_arc, b.kind, b.is_curved_arc, a.kind) {
        (true, PrimKind::Line, _, _) => (a, b),
        (_, _, true, PrimKind::Line) => (b, a),
        _ => return false,
    };
    let (Some(&l0), Some(&l1)) = (line_p.samples.first(), line_p.samples.last()) else {
        return false;
    };
    if let Some((center, radius)) = arc_p.arc_center_radius {
        let tol = (3.5 * eps).max(0.08 * radius);
        let at_center = (l0[0] - center[0]).hypot(l0[1] - center[1]) <= tol
            || (l1[0] - center[0]).hypot(l1[1] - center[1]) <= tol;
        return at_center && (line_p.length - radius).abs() <= 0.25 * radius;
    }
    if arc_p.samples.len() >= 5 {
        let p_a = arc_p.samples[0];
        let p_b = arc_p.samples[arc_p.samples.len() - 1];
        let touch_tol = (3.5 * eps).max(0.08 * line_p.length);
        let hinge = if (l0[0] - p_a[0]).hypot(l0[1] - p_a[1]) <= touch_tol
            || (l0[0] - p_b[0]).hypot(l0[1] - p_b[1]) <= touch_tol
        {
            l1
        } else if (l1[0] - p_a[0]).hypot(l1[1] - p_a[1]) <= touch_tol
            || (l1[0] - p_b[0]).hypot(l1[1] - p_b[1]) <= touch_tol
        {
            l0
        } else {
            return false;
        };
        let da = (hinge[0] - p_a[0]).hypot(hinge[1] - p_a[1]);
        let db = (hinge[0] - p_b[0]).hypot(hinge[1] - p_b[1]);
        return (da - line_p.length).abs() <= 0.15 * line_p.length
            && (db - line_p.length).abs() <= 0.15 * line_p.length;
    }
    false
}

fn build_subgraph_cand(idxs: Vec<usize>, prims: &[Prim2D]) -> SubgraphCand {
    let mut sorted = idxs;
    sorted.sort_by_key(|&i| prims[i].handle.value());
    let handles: Vec<Handle> = sorted.iter().map(|&i| prims[i].handle).collect();
    let mut total_len = 0.0;
    let mut wx = 0.0;
    let mut wy = 0.0;
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut type_sig = [0u16; 6];
    for &i in &sorted {
        let p = &prims[i];
        min_x = min_x.min(p.bbox[0]);
        min_y = min_y.min(p.bbox[1]);
        max_x = max_x.max(p.bbox[2]);
        max_y = max_y.max(p.bbox[3]);
        let k_idx = match p.kind {
            PrimKind::Line => 0,
            PrimKind::OpenPoly => 1,
            PrimKind::ClosedPoly => 2,
            PrimKind::Arc => 3,
            PrimKind::Circle => 4,
            PrimKind::Ellipse => 5,
        };
        type_sig[k_idx] = type_sig[k_idx].saturating_add(1);
        let ns = p.samples.len().max(1) as f64;
        let px = p.samples.iter().map(|s| s[0]).sum::<f64>() / ns;
        let py = p.samples.iter().map(|s| s[1]).sum::<f64>() / ns;
        wx += px * p.length;
        wy += py * p.length;
        total_len += p.length;
    }
    let centroid = if total_len > 1e-9 {
        [wx / total_len, wy / total_len]
    } else {
        [0.5 * (min_x + max_x), 0.5 * (min_y + max_y)]
    };
    let diag = (max_x - min_x).hypot(max_y - min_y);
    let rho_diag = (diag / total_len.max(1e-9)).clamp(0.0, 2.0);
    let (mut sx, mut sy, mut cnt) = (0.0_f64, 0.0_f64, 0.0_f64);
    for &i in &sorted {
        for p in &prims[i].samples {
            sx += p[0];
            sy += p[1];
            cnt += 1.0;
        }
    }
    let (mx, my) = (sx / cnt.max(1.0), sy / cnt.max(1.0));
    let (mut cxx, mut cyy, mut cxy) = (0.0_f64, 0.0_f64, 0.0_f64);
    for &i in &sorted {
        for p in &prims[i].samples {
            let (dx, dy) = (p[0] - mx, p[1] - my);
            cxx += dx * dx;
            cyy += dy * dy;
            cxy += dx * dy;
        }
    }
    let tr = (cxx + cyy) / cnt.max(1.0);
    let disc = (((cxx - cyy) / cnt.max(1.0)).powi(2) + 4.0 * (cxy / cnt.max(1.0)).powi(2)).sqrt();
    let max_std = (0.5 * (tr + disc)).max(1e-12).sqrt();
    let min_std = (0.5 * (tr - disc)).max(0.0).sqrt();
    let rho_shape = (min_std / max_std).clamp(0.0, 1.0);
    SubgraphCand {
        prim_idxs: sorted,
        handles,
        centroid,
        total_len,
        diag,
        rho_diag,
        rho_shape,
        type_sig,
    }
}

fn anchor_sector_obb_members(
    a_idx: usize,
    prims: &[Prim2D],
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    eps: f64,
) -> Option<Vec<usize>> {
    let a = &prims[a_idx];
    if !a.is_curved_arc || a.samples.len() < 3 {
        return None;
    }
    let p_start = a.samples[0];
    let p_end = a.samples[a.samples.len() - 1];
    let p_mid = a.samples[a.samples.len() / 2];
    let chord_dx = p_end[0] - p_start[0];
    let chord_dy = p_end[1] - p_start[1];
    let chord_len = chord_dx.hypot(chord_dy);
    if chord_len <= 4.0 * eps {
        return None;
    }
    let cx = [chord_dx / chord_len, chord_dy / chord_len];
    let m_chord = [0.5 * (p_start[0] + p_end[0]), 0.5 * (p_start[1] + p_end[1])];
    let bx_raw = p_mid[0] - m_chord[0];
    let by_raw = p_mid[1] - m_chord[1];
    let blen = bx_raw.hypot(by_raw);
    if blen <= 2.0 * eps {
        return None;
    }
    let bx = [bx_raw / blen, by_raw / blen];
    // 45° rotated radial axes of a 90° door swing arc at arbitrary building orientation:
    let e1 = [
        (cx[0] + bx[0]) * FRAC_1_SQRT_2,
        (cx[1] + bx[1]) * FRAC_1_SQRT_2,
    ];
    let e2 = [
        (-cx[0] + bx[0]) * FRAC_1_SQRT_2,
        (-cx[1] + bx[1]) * FRAC_1_SQRT_2,
    ];
    let mut u0 = f64::INFINITY;
    let mut u1 = f64::NEG_INFINITY;
    let mut v0 = f64::INFINITY;
    let mut v1 = f64::NEG_INFINITY;
    for s in &a.samples {
        let u = s[0] * e1[0] + s[1] * e1[1];
        let v = s[0] * e2[0] + s[1] * e2[1];
        u0 = u0.min(u);
        u1 = u1.max(u);
        v0 = v0.min(v);
        v1 = v1.max(v);
    }
    let pad = 3.5 * eps;
    let u_lo = u0 - pad;
    let u_hi = u1 + pad;
    let v_lo = v0 - pad;
    let v_hi = v1 + pad;
    let det = e1[0] * e2[1] - e1[1] * e2[0];
    let env = if det.abs() > 1e-6 {
        let mut bx0 = f64::INFINITY;
        let mut by0 = f64::INFINITY;
        let mut bx1 = f64::NEG_INFINITY;
        let mut by1 = f64::NEG_INFINITY;
        for (u, v) in [(u_lo, v_lo), (u_lo, v_hi), (u_hi, v_lo), (u_hi, v_hi)] {
            let x = (e2[1] * u - e1[1] * v) / det;
            let y = (-e2[0] * u + e1[0] * v) / det;
            bx0 = bx0.min(x);
            by0 = by0.min(y);
            bx1 = bx1.max(x);
            by1 = by1.max(y);
        }
        AABB::from_corners([bx0, by0], [bx1, by1])
    } else {
        AABB::from_corners(
            [a.bbox[0] - chord_len, a.bbox[1] - chord_len],
            [a.bbox[2] + chord_len, a.bbox[3] + chord_len],
        )
    };
    let mut members = Vec::new();
    for it in tree.locate_in_envelope_intersecting(env) {
        let cand = &prims[it.data];
        if cand.layer != a.layer {
            continue;
        }
        let inside = cand.samples.iter().all(|s| {
            let u = s[0] * e1[0] + s[1] * e1[1];
            let v = s[0] * e2[0] + s[1] * e2[1];
            u >= u_lo && u <= u_hi && v >= v_lo && v <= v_hi
        });
        if inside {
            members.push(it.data);
            if members.len() > MAX_SUBGRAPH_PRIMS {
                return None;
            }
        }
    }
    (members.len() >= MIN_SUBGRAPH_PRIMS && members.len() <= MAX_SUBGRAPH_PRIMS).then_some(members)
}

fn extract_candidate_subgraphs(
    prims: &[Prim2D],
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    sheet_diag: f64,
    eps: f64,
) -> Vec<SubgraphCand> {
    let max_span = MAX_ANCHOR_SHEET_FRAC * sheet_diag;
    let mut seen_sets: HashSet<Vec<Handle>> = HashSet::new();
    let mut out = Vec::new();

    let mut try_push = |idxs: Vec<usize>| {
        if !passes_structural_gates(&idxs, prims, tree, eps) {
            return;
        }
        let cand = build_subgraph_cand(idxs, prims);
        if cand.diag <= max_span && seen_sets.insert(cand.handles.clone()) {
            out.push(cand);
        }
    };

    // Extractor A: Connected / strictly-enclosed local spatial islands (segment-envelope pruned).
    let mut uf = UnionFind::new(prims.len());
    for (i, p) in prims.iter().enumerate() {
        let d_i = (p.bbox[2] - p.bbox[0]).hypot(p.bbox[3] - p.bbox[1]);
        if d_i > max_span {
            continue;
        }
        let check_enclosure = matches!(p.kind, PrimKind::ClosedPoly | PrimKind::Circle) && {
            let env = AABB::from_corners(
                [p.bbox[0] - 2.5 * eps, p.bbox[1] - 2.5 * eps],
                [p.bbox[2] + 2.5 * eps, p.bbox[3] + 2.5 * eps],
            );
            tree.locate_in_envelope_intersecting(env)
                .take(MAX_SUBGRAPH_PRIMS * 2 + 1)
                .count()
                <= MAX_SUBGRAPH_PRIMS * 2
        };
        if check_enclosure {
            let env = AABB::from_corners(
                [p.bbox[0] - 2.5 * eps, p.bbox[1] - 2.5 * eps],
                [p.bbox[2] + 2.5 * eps, p.bbox[3] + 2.5 * eps],
            );
            for other in tree.locate_in_envelope_intersecting(env) {
                let j = other.data;
                if j <= i {
                    continue;
                }
                let q = &prims[j];
                let d_j = (q.bbox[2] - q.bbox[0]).hypot(q.bbox[3] - q.bbox[1]);
                if d_j <= max_span && p.layer == q.layer && prim_touches_or_encloses(p, q, eps) {
                    uf.union(i, j);
                }
            }
        } else {
            for_each_touch_candidate(p, tree, eps, |j| {
                if j <= i {
                    return;
                }
                let q = &prims[j];
                let d_j = (q.bbox[2] - q.bbox[0]).hypot(q.bbox[3] - q.bbox[1]);
                if d_j <= max_span && p.layer == q.layer && prim_touches_or_encloses(p, q, eps) {
                    uf.union(i, j);
                }
            });
        }
    }
    let mut comp_map: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..prims.len() {
        comp_map.entry(uf.find(i)).or_default().push(i);
    }
    for idxs in comp_map.into_values() {
        if (MIN_SUBGRAPH_PRIMS..=MAX_SUBGRAPH_PRIMS).contains(&idxs.len()) {
            try_push(idxs);
        }
    }

    // Extractor B: Anchor-directed AABB & 45°-sector OBB induced subgraphs (separates doors &
    // windows from adjacent walls even when all geometry sits on layer `"0"`!).
    for (a_idx, a) in prims.iter().enumerate() {
        if !a.is_anchor {
            continue;
        }
        let d_a = (a.bbox[2] - a.bbox[0]).hypot(a.bbox[3] - a.bbox[1]);
        if d_a < 4.0 * eps || d_a > max_span {
            continue;
        }
        let pad = 3.5 * eps;
        let env = AABB::from_corners(
            [a.bbox[0] - pad, a.bbox[1] - pad],
            [a.bbox[2] + pad, a.bbox[3] + pad],
        );
        let aabb_members: Vec<usize> = tree
            .locate_in_envelope_intersecting(env)
            .take(MAX_SUBGRAPH_PRIMS * 12)
            .map(|it| it.data)
            .filter(|&j| prims[j].layer == a.layer && bbox_contains(a.bbox, prims[j].bbox, pad))
            .take(MAX_SUBGRAPH_PRIMS + 1)
            .collect();
        if (MIN_SUBGRAPH_PRIMS..=MAX_SUBGRAPH_PRIMS).contains(&aabb_members.len()) {
            try_push(aabb_members);
        }
        if let Some(obb_members) = anchor_sector_obb_members(a_idx, prims, tree, eps) {
            try_push(obb_members);
        }
    }
    out
}

fn transform_local_pt(local: [f64; 2], pose: Pose2D, target_c: [f64; 2]) -> [f64; 2] {
    let sx_x = local[0];
    let sy_y = pose.sy * local[1];
    let (s, c) = pose.rot_rad.sin_cos();
    [
        target_c[0] + c * sx_x - s * sy_y,
        target_c[1] + s * sx_x + c * sy_y,
    ]
}

fn prim_pair_match_cost(
    p0: &Prim2D,
    c0: [f64; 2],
    p1: &Prim2D,
    c1: [f64; 2],
    pose_tol: (Pose2D, f64),
) -> Option<f64> {
    let (pose, tol) = pose_tol;
    if p0.kind != p1.kind || p0.layer != p1.layer || (p0.length - p1.length).abs() > tol * 3.0 {
        return None;
    }
    let mut max_d = 0.0_f64;
    for &s0 in &p0.samples {
        let mapped = transform_local_pt([s0[0] - c0[0], s0[1] - c0[1]], pose, c1);
        let min_d = p1
            .samples
            .iter()
            .map(|s1| (mapped[0] - s1[0]).hypot(mapped[1] - s1[1]))
            .fold(f64::INFINITY, f64::min);
        if min_d > tol * 2.2 {
            return None;
        }
        max_d = max_d.max(min_d);
    }
    Some(max_d)
}

fn farthest_feature_angles(cand: &SubgraphCand, prims: &[Prim2D]) -> Vec<f64> {
    let mut dists: Vec<(f64, f64)> = Vec::new();
    for &idx in &cand.prim_idxs {
        for &s in &prims[idx].samples {
            let dx = s[0] - cand.centroid[0];
            let dy = s[1] - cand.centroid[1];
            let r = dx.hypot(dy);
            if r > 1e-5 {
                dists.push((r, dy.atan2(dx)));
            }
        }
    }
    let max_r = dists.iter().map(|d| d.0).fold(0.0_f64, f64::max);
    if max_r <= 1e-5 {
        return vec![0.0];
    }
    let mut angles: Vec<f64> = Vec::new();
    for (r, ang) in dists {
        if r >= 0.97 * max_r
            && !angles.iter().any(|&prev| {
                let d = (ang - prev).abs().rem_euclid(TAU);
                d.min(TAU - d) <= 3.0_f64.to_radians()
            })
        {
            angles.push(ang);
            if angles.len() >= 8 {
                break;
            }
        }
    }
    if angles.is_empty() {
        angles.push(0.0);
    }
    angles
}

fn find_isometry_pose(
    tmpl: &SubgraphCand,
    inst: &SubgraphCand,
    prims: &[Prim2D],
    eps: f64,
) -> Option<Pose2D> {
    if tmpl.type_sig != inst.type_sig || tmpl.prim_idxs.len() != inst.prim_idxs.len() {
        return None;
    }
    let tol = (0.012 * tmpl.diag).max(3.0 * eps);
    if (tmpl.total_len - inst.total_len).abs() > tol * (tmpl.prim_idxs.len() as f64) * 2.0 {
        return None;
    }
    let a0_list = farthest_feature_angles(tmpl, prims);
    let a1_list = farthest_feature_angles(inst, prims);
    let a0 = a0_list[0];
    let m = tmpl.prim_idxs.len();

    for sy in [1.0_f64, -1.0_f64] {
        let base_a0 = if sy > 0.0 { a0 } else { -a0 };
        for &a1 in &a1_list {
            let pose = Pose2D {
                rot_rad: (a1 - base_a0).rem_euclid(TAU),
                sy,
            };
            let all_ok = super::block_attrib::exact_bipartite_prim_match(m, |ri, ci| {
                prim_pair_match_cost(
                    &prims[tmpl.prim_idxs[ri]],
                    tmpl.centroid,
                    &prims[inst.prim_idxs[ci]],
                    inst.centroid,
                    (pose, tol),
                )
            });
            if all_ok {
                return Some(pose);
            }
        }
    }
    None
}

fn translate_entity_to_block_local(e: &EntityType, origin: [f64; 2]) -> Option<EntityType> {
    let ox = origin[0];
    let oy = origin[1];
    let mut cloned = e.clone();
    cloned.common_mut().handle = Handle::NULL;
    // Each INSERT has its own sources. Never copy the template placement onto all instances.
    cloned.common_mut().extended_data.remove_record(cad_kernel::origin::APP);
    match &mut cloned {
        EntityType::Line(l) => {
            l.start.x -= ox;
            l.start.y -= oy;
            l.end.x -= ox;
            l.end.y -= oy;
        }
        EntityType::LwPolyline(lp) => {
            for v in &mut lp.vertices {
                v.location = Vector2::new(v.location.x - ox, v.location.y - oy);
            }
        }
        EntityType::Circle(c) => {
            c.center.x -= ox;
            c.center.y -= oy;
        }
        EntityType::Arc(a) => {
            a.center.x -= ox;
            a.center.y -= oy;
        }
        EntityType::Ellipse(el) => {
            el.center.x -= ox;
            el.center.y -= oy;
        }
        _ => return None,
    }
    Some(cloned)
}

pub(super) fn allocate_named_block(doc: &mut CadDocument, name: &str) -> Option<Handle> {
    let mut record = BlockRecord::new(name);
    record.handle = doc.allocate_handle();
    record.block_entity_handle = doc.allocate_handle();
    record.block_end_handle = doc.allocate_handle();
    record.flags.anonymous = false;
    record.units = doc.header.insertion_units;
    let h = record.handle;
    doc.block_records.add(record).ok().map(|_| h)
}

struct AcceptedCluster {
    template_idx: usize,
    instances: Vec<(usize, Pose2D)>,
    score: f64,
}

fn cluster_bucket_subgraphs(
    indices: &[usize],
    cands: &[SubgraphCand],
    prims: &[Prim2D],
    eps: f64,
    out: &mut Vec<AcceptedCluster>,
) {
    let mut sorted = indices.to_vec();
    sorted.sort_by(|&a, &b| cands[a].total_len.total_cmp(&cands[b].total_len));
    let mut assigned = vec![false; sorted.len()];
    for a_pos in 0..sorted.len() {
        if assigned[a_pos] {
            continue;
        }
        let tmpl_ci = sorted[a_pos];
        let m = cands[tmpl_ci].prim_idxs.len();
        let max_len_diff = (0.012 * cands[tmpl_ci].diag).max(3.0 * eps) * (m as f64) * 2.0;
        let mut insts = vec![(
            tmpl_ci,
            Pose2D {
                rot_rad: 0.0,
                sy: 1.0,
            },
        )];
        let mut used_in_cluster: HashSet<Handle> =
            cands[tmpl_ci].handles.iter().copied().collect();

        for b_pos in (a_pos + 1)..sorted.len() {
            let other_ci = sorted[b_pos];
            if cands[other_ci].total_len - cands[tmpl_ci].total_len > max_len_diff {
                break;
            }
            if assigned[b_pos] {
                continue;
            }
            if cands[other_ci]
                .handles
                .iter()
                .any(|h| used_in_cluster.contains(h))
            {
                continue;
            }
            if let Some(pose) = find_isometry_pose(&cands[tmpl_ci], &cands[other_ci], prims, eps) {
                assigned[b_pos] = true;
                used_in_cluster.extend(cands[other_ci].handles.iter().copied());
                insts.push((other_ci, pose));
            }
        }
        let k = insts.len();
        // Gate G1: Exact MDL positive entity savings `(m - 1) * (k - 1) >= 2`.
        if k >= 2 && (m - 1) * (k - 1) >= 2 {
            assigned[a_pos] = true;
            let score = ((m - 1) * (k - 1)) as f64 * cands[tmpl_ci].total_len;
            out.push(AcceptedCluster {
                template_idx: tmpl_ci,
                instances: insts,
                score,
            });
        }
    }
}

struct MaterializeCtx<'a> {
    cands: &'a [SubgraphCand],
    prims: &'a [Prim2D],
    text_idx: &'a super::block_attrib::TextIndex,
    eps: f64,
    claimed: &'a mut HashSet<Handle>,
    doomed: &'a mut Vec<Handle>,
    next_blk_num: &'a mut usize,
    report: &'a mut BlockifyReport,
    recovery: &'a mut super::Recovery,
}

fn union_cand_bbox(cand: &SubgraphCand, prims: &[Prim2D]) -> [f64; 4] {
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for &pi in &cand.prim_idxs {
        let pb = prims[pi].bbox;
        b[0] = b[0].min(pb[0]);
        b[1] = b[1].min(pb[1]);
        b[2] = b[2].max(pb[2]);
        b[3] = b[3].max(pb[3]);
    }
    b
}

fn pad_bbox(b: [f64; 4], pad: f64) -> [f64; 4] {
    [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad]
}

fn dominant_layer(cand: &SubgraphCand, prims: &[Prim2D]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for &pi in &cand.prim_idxs {
        *counts.entry(prims[pi].layer.as_str()).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(k, _)| k.to_owned())
        .unwrap_or_else(|| "0".to_owned())
}

fn materialize_accepted_cluster(
    doc: &mut CadDocument,
    cl: AcceptedCluster,
    ctx: &mut MaterializeCtx<'_>,
) {
    let tmpl = &ctx.cands[cl.template_idx];
    let m = tmpl.handles.len();
    let valid_insts: Vec<(usize, Pose2D)> = cl
        .instances
        .into_iter()
        .filter(|(ci, _)| ctx.cands[*ci].handles.iter().all(|h| !ctx.claimed.contains(h)))
        .collect();
    if valid_insts.len() < 2 || (m - 1) * (valid_insts.len() - 1) < 2 {
        return;
    }
    while doc
        .block_records
        .contains(&format!("PDF_BLK_{}", *ctx.next_blk_num))
    {
        *ctx.next_blk_num += 1;
    }
    let blk_name = format!("PDF_BLK_{}", *ctx.next_blk_num);
    *ctx.next_blk_num += 1;

    let local_ents: Vec<EntityType> = tmpl
        .handles
        .iter()
        .filter_map(|&h| {
            doc.get_entity(h)
                .and_then(|e| translate_entity_to_block_local(e, tmpl.centroid))
        })
        .collect();
    if local_ents.len() != m {
        return;
    }
    let Some(br_handle) = allocate_named_block(doc, &blk_name) else {
        return;
    };
    for mut le in local_ents {
        le.common_mut().owner_handle = br_handle;
        if let Err(err) = doc.add_entity(le) {
            crate::cad_trace!("cad_recover.add_block_part_failed", "error" => format!("{err}"));
        }
    }

    let common_layer = ctx.prims[tmpl.prim_idxs[0]].layer.clone();
    let sample_cand = &ctx.cands[valid_insts[0].0];
    let sample_bbox = union_cand_bbox(sample_cand, ctx.prims);
    let crop_bbox = pad_bbox(sample_bbox, (0.35 * sample_cand.diag).max(4.0 * ctx.eps));
    let has_closed_outer = tmpl.prim_idxs.iter().any(|&pi| {
        let p = &ctx.prims[pi];
        matches!(p.kind, PrimKind::Circle | PrimKind::Ellipse | PrimKind::ClosedPoly)
            && (p.bbox[2] - p.bbox[0]) >= 0.85 * (sample_bbox[2] - sample_bbox[0])
            && (p.bbox[3] - p.bbox[1]) >= 0.85 * (sample_bbox[3] - sample_bbox[1])
    });
    let inst_geom_keys: Vec<([f64; 4], [f64; 2])> = valid_insts
        .iter()
        .map(|(ci, _)| (union_cand_bbox(&ctx.cands[*ci], ctx.prims), ctx.cands[*ci].centroid))
        .collect();
    let matched_texts = has_closed_outer
        .then(|| {
            super::block_attrib::match_cluster_varying_texts(
                ctx.text_idx,
                &inst_geom_keys,
                tmpl.diag,
                ctx.claimed,
                ctx.eps,
            )
        })
        .flatten();
    let attdef_handle = matched_texts.as_ref().and_then(|t_idxs| {
        let tmpl_text = &ctx.text_idx.items[t_idxs[0]].snapshot;
        super::block_attrib::add_tag_attdef(doc, &blk_name, br_handle, tmpl_text, tmpl.centroid)
    });

    let mut sample_insert_handle = String::new();
    let mut created_inserts = 0usize;
    for (idx_pos, (ci, pose)) in valid_insts.iter().enumerate() {
        let inst_cand = &ctx.cands[*ci];
        let mut ins = Insert::new(
            blk_name.clone(),
            Vector3::new(inst_cand.centroid[0], inst_cand.centroid[1], 0.0),
        )
        .with_scale(1.0, pose.sy, 1.0)
        .with_rotation(pose.rot_rad);
        ins.common.layer = common_layer.clone();
        let consumed_text = attdef_handle.zip(matched_texts.as_ref()).map(|(ad_h, t_idxs)| {
            let tc = &ctx.text_idx.items[t_idxs[idx_pos]];
            super::block_attrib::attach_tag_attrib_to_insert(doc, &mut ins, ad_h, &tc.snapshot);
            tc.handle
        });
        if let Ok(ins_h) = doc.add_entity(crate::expander::insert_entity(ins)) {
            ctx.recovery.derive(
                doc,
                ins_h,
                inst_cand.handles.iter().copied().chain(consumed_text),
            );
            if sample_insert_handle.is_empty() {
                sample_insert_handle = format!("{:X}", ins_h.value());
            }
            created_inserts += 1;
            ctx.report.inserts_recovered += 1;
            if let Some(th) = consumed_text {
                ctx.claimed.insert(th);
                ctx.doomed.push(th);
                ctx.report.attributes_recovered += 1;
            }
            for &h in &inst_cand.handles {
                ctx.claimed.insert(h);
                ctx.doomed.push(h);
            }
        }
    }
    ctx.report.recovered_blocks.push(RecoveredBlockSummary {
        name: blk_name,
        insert_count: created_inserts,
        entity_count: m,
        layer: common_layer,
        sample_insert_handle,
        sample_bbox,
        crop_bbox,
    });
    ctx.report.blocks_recovered += 1;
}

fn collect_singleton_symbols(
    cands: &[SubgraphCand],
    prims: &[Prim2D],
    claimed: &HashSet<Handle>,
    sheet_diag: f64,
    eps: f64,
) -> Vec<SingletonSymbolRoi> {
    const MAX_SINGLETON_CANDIDATES: usize = 24;
    let mut eligible: Vec<usize> = cands
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            (3..=32).contains(&c.handles.len())
                && c.diag <= 0.12 * sheet_diag
                && !c.handles.iter().any(|h| claimed.contains(h))
                && c.prim_idxs.iter().any(|&i| prims[i].is_anchor)
        })
        .map(|(i, _)| i)
        .collect();
    eligible.sort_by(|&a, &b| {
        cands[b]
            .handles
            .len()
            .cmp(&cands[a].handles.len())
            .then_with(|| cands[b].total_len.total_cmp(&cands[a].total_len))
    });

    let mut used: HashSet<Handle> = claimed.clone();
    let mut out = Vec::new();
    for ci in eligible {
        if out.len() >= MAX_SINGLETON_CANDIDATES {
            break;
        }
        let cand = &cands[ci];
        if cand.handles.iter().any(|h| used.contains(h)) {
            continue;
        }
        used.extend(cand.handles.iter().copied());
        let mut handles: Vec<String> = cand
            .handles
            .iter()
            .map(|h| format!("{:X}", h.value()))
            .collect();
        handles.sort();
        let bbox = union_cand_bbox(cand, prims);
        let crop_bbox = pad_bbox(bbox, (0.35 * cand.diag).max(4.0 * eps));
        out.push(SingletonSymbolRoi {
            entity_count: handles.len(),
            handles,
            layer: dominant_layer(cand, prims),
            centroid: cand.centroid,
            bbox,
            crop_bbox,
        });
    }
    out
}

/// Cluster congruent repeated 2D symbols and anchor-OBB subgraphs into `PDF_BLK_{n}` block
/// definitions + `Insert` references. Entities in `shield` never become block members.
pub(crate) fn recover_repeated_blocks(
    doc: &mut CadDocument,
    recovery: &mut super::Recovery,
    shield: &HashSet<Handle>,
) -> BlockifyReport {
    let mut report = BlockifyReport::default();
    let prims: Vec<Prim2D> = doc
        .entities()
        .filter(|e| !shield.contains(&e.common().handle))
        .filter_map(sample_entity_2d)
        .collect();
    if prims.len() < 3 {
        return report;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in &prims {
        min_x = min_x.min(p.bbox[0]);
        min_y = min_y.min(p.bbox[1]);
        max_x = max_x.max(p.bbox[2]);
        max_y = max_y.max(p.bbox[3]);
    }
    let sheet_diag = (max_x - min_x).hypot(max_y - min_y).max(10.0);
    let eps = (sheet_diag * 1.2e-4).clamp(1e-3, 2.0);

    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = prims
        .iter()
        .enumerate()
        .map(|(i, p)| {
            GeomWithData::new(
                Rectangle::from_corners([p.bbox[0], p.bbox[1]], [p.bbox[2], p.bbox[3]]),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);
    let t_ext = std::time::Instant::now();
    let cands = extract_candidate_subgraphs(&prims, &tree, sheet_diag, eps);
    let extract_ms = t_ext.elapsed().as_millis() as u64;
    if cands.is_empty() {
        crate::cad_trace!(
            "cad_recover.blockify_sub",
            "cands" => 0usize,
            "extract_ms" => extract_ms,
            "cluster_ms" => 0u64,
            "mat_ms" => 0u64
        );
        return report;
    }

    let mut cluster_ms = 0u64;
    let mut mat_ms = 0u64;
    let mut claimed: HashSet<Handle> = HashSet::new();
    if cands.len() >= 2 {
        let t_cl = std::time::Instant::now();
        const BIN_STEP: f64 = 0.05;
        let probe_bins = |val: f64| -> Vec<i32> {
            let q = (val / BIN_STEP).floor() as i32;
            let frac = val - (q as f64) * BIN_STEP;
            if frac < 0.02 {
                vec![q, q - 1]
            } else if frac > 0.03 {
                vec![q, q + 1]
            } else {
                vec![q]
            }
        };
        let mut buckets: BTreeMap<(usize, [u16; 6], i32, i32), Vec<usize>> = BTreeMap::new();
        for (ci, c) in cands.iter().enumerate() {
            for qd in probe_bins(c.rho_diag) {
                for qs in probe_bins(c.rho_shape) {
                    buckets
                        .entry((c.prim_idxs.len(), c.type_sig, qd, qs))
                        .or_default()
                        .push(ci);
                }
            }
        }
        let mut raw_clusters: Vec<AcceptedCluster> = Vec::new();
        for indices in buckets.into_values() {
            if indices.len() >= 2 {
                cluster_bucket_subgraphs(&indices, &cands, &prims, eps, &mut raw_clusters);
            }
        }
        raw_clusters.sort_by(|a, b| b.score.total_cmp(&a.score));
        cluster_ms = t_cl.elapsed().as_millis() as u64;
        let t_mat = std::time::Instant::now();
        let text_idx = super::block_attrib::TextIndex::build(doc);
        let mut next_blk_num = 1usize;
        let mut doomed: Vec<Handle> = Vec::new();
        let mut mctx = MaterializeCtx {
            cands: &cands,
            prims: &prims,
            text_idx: &text_idx,
            eps,
            claimed: &mut claimed,
            doomed: &mut doomed,
            next_blk_num: &mut next_blk_num,
            report: &mut report,
            recovery,
        };
        for cl in raw_clusters {
            materialize_accepted_cluster(doc, cl, &mut mctx);
        }
        report.primitives_replaced = doc.remove_entities(doomed).len();
        mat_ms = t_mat.elapsed().as_millis() as u64;
    }
    crate::cad_trace!(
        "cad_recover.blockify_sub",
        "cands" => cands.len(),
        "extract_ms" => extract_ms,
        "cluster_ms" => cluster_ms,
        "mat_ms" => mat_ms
    );
    report.recovered_blocks.sort_by(|a, b| {
        b.insert_count
            .cmp(&a.insert_count)
            .then_with(|| a.name.cmp(&b.name))
    });
    if report.recovered_blocks.len() > MAX_INLINE_BLOCK_SUMMARIES {
        report.recovered_blocks_truncated = true;
        report.recovered_blocks.truncate(MAX_INLINE_BLOCK_SUMMARIES);
    }
    report.singleton_symbols =
        collect_singleton_symbols(&cands, &prims, &claimed, sheet_diag, eps);
    report
}
